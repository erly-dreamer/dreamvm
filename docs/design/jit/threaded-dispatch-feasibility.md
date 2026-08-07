# Why DREAM keeps switch dispatch

Status: rejected experiment; reopen only with new compiler and benchmark evidence

## Decision

DREAM keeps the interpreter's inlined Rust `match` dispatch. Neither a stable
function-pointer table nor nightly `become`-based threaded dispatch improved
the interpreter shape DREAM uses:

- a function-pointer table was about 3.2-3.6 times slower than the switch in
  the structural proxy;
- `become` was near parity on a seven-opcode proxy, then about 1.4-1.8 times
  slower on a 256-opcode proxy; and
- guaranteed tail calls are not available on DREAM's pinned stable toolchain.

The result is specific to DREAM's representation. It does not dispute that
direct threading can work well in a C interpreter whose program counter and
other hot state remain in registers across handlers.

## What was measured

The experiment compared three optimized dispatch loops built around the same
workload:

1. an inlined `match`, matching DREAM's current organization;
2. a stable `[fn(&mut State, ...) -> ...]` handler table; and
3. nightly `become` handlers with a uniform signature and tail dispatch.

The proxy used a wide opcode enum, mutable interpreter state behind a pointer,
a result-shaped handler ABI, hot and cold opcode groups, and a tight
decrement-and-branch loop. It was intentionally not a substitute for a full VM
benchmark. Its purpose was to answer whether either dispatch mechanism was
promising enough to justify rewriting DREAM's reduction, GC, exception, and
yield boundaries.

The stable handler table lost immediately. Its indirect call per opcode also
prevented the optimizer from seeing across adjacent operations.

The tail-call version used real guaranteed tail calls and constant stack on a
nightly compiler. A small opcode set was roughly even with the switch. With a
wide opcode set closer to DREAM's interpreter, both tested threaded forms
regressed by roughly 40-80 percent.

The exact historical harness and raw output remain available in Git history.
The ratios above are the durable result; they are not a current performance
baseline for the VM as a whole.

## Why it lost

Classic direct-threading wins rely on two properties that DREAM's safe Rust
interpreter does not have.

First, DREAM's hot state lives behind `&mut Dispatcher`. Splitting handlers
into separate functions forces them to reload the instruction pointer,
register slabs, and reduction state through that pointer. The inlined switch
keeps the loop in one function, giving LLVM more freedom to retain state in
registers.

Second, the Rust handlers still select their successor through a shared
tagged-enum table. OTP's computed-goto interpreter stores handler addresses in
the instruction stream. Reproducing that property with Rust function pointers
is the stable handler-table design that already measured substantially worse.

`become` also requires caller and callee signatures to match exactly. Every
handler would therefore need to fetch its own operands from the instruction
stream instead of receiving typed operands. That constraint makes a real
conversion a whole-loop redesign, not a local dispatch substitution.

## Current consequence

Threaded dispatch is not part of the v0.8 performance program. Work should
continue on measured costs that fit the existing architecture: JIT coverage,
term construction and copying, process-row access, mailbox behavior, and
native-boundary conversion.

The old argument that threaded dispatch might close an application throughput
gap also does not hold. The measured alternative made dispatch slower, and the
application residuals include mailbox, copying, scheduling, and protocol work
that a dispatch-only change would not remove.

This is not a permanent ban on research. It is a requirement to bring stronger
evidence before paying the cost and risk of another interpreter-wide rewrite.

## Reopen criteria

Revisit the decision only when all of the following are true:

- guaranteed tail calls are stable on a Rust release DREAM is willing to pin;
- an in-DREAM prototype beats the current switch by at least the performance
  bar required by ADR 0009 on a realistic instruction stream;
- the design explains how hot interpreter state remains register-resident
  across handlers; and
- differential and scheduler tests prove unchanged exception behavior,
  reduction accounting, preemption, GC root safety, pending self-GC handling,
  and yield/resume behavior.

A proposal that meets those conditions needs a new ADR because it changes the
VM's hottest control-flow and toolchain assumptions.

## References

- [ADR 0018](../../decisions/0018-jit-tier2-trigger-re-evaluation.md) identified
  threaded dispatch as a candidate that still needed measurement.
- [ADR 0009](../../decisions/0009-feature-gated-unsafe-performance.md) defines the
  evidence required for high-risk performance work.
- [Performance status](../../perf/status.md) is the source for current workload
  gaps; do not carry the historical ratios in this note forward as present-day
  results.
- [Gate-2 JIT program](../archive/gate2-jit-program.md) describes the active path for
  reducing interpreter exposure without replacing the dispatch loop.
- OTP's reference dispatch is in
  `erts/emulator/beam/emu/beam_emu.c` in the pinned source checkout.
