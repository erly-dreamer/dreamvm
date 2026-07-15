# Live JIT deopt re-entry

- **Lever**: re-run a deopting leaf in its current interpreter process.
- **Status**: landed.
- **Safe/unsafe**: safe protocol change around the existing `unsafe-jit` path;
  no new unsafe code.

## Problem

A same-module leaf specialization miss used to call
`call_function_shared_with_epoch_and_bif_table`. That helper constructed a
temporary `ProcessImpl`, copied the saved arguments into its arena, and ran a
non-preemptible dispatcher without the scheduled process's context. A
frame-pointer profile of the 200-expression EEx compile probe attributed about
10% inclusive time to that fallback and about 5% to its argument deep copy.

The copy could not safely be removed while retaining the temporary process.
Arena-backed terms belong to the caller's region; letting another process borrow
those words would make its GC and lifetime rules unsound. Recursively dispatching
the existing `ProcessImpl` was also the wrong shape: the outer dispatcher already
owns its instruction pointer, call stack, exception state, and scheduler
boundary.

## Change

The live hook now restores `x_regs[0..arity]` and returns
`LeafJitOutcome::NotCompiled` for every deopt. The existing `op_call` or
`op_call_ext` then performs the call normally in the running process. This uses
the same mechanism cross-module deopts already needed for late binding.

The standalone JIT runner has no dispatcher to resume, so it retains the
context-free `call_function` fallback. Defensive recursion BAIL also retains its
temporary fallback after demoting the recursion unit first.

This division preserves the live process's:

- arena and GC roots;
- reduction budget and scheduler preemption;
- call stack and exception reconstruction;
- module table and code-load epoch; and
- process-aware services and trap/resume state.

The regression test forces a compiled fixnum `add/2` leaf to deopt on float
arguments through the live-hook protocol. It checks `NotCompiled`, exact
argument restoration, and an unchanged reduction budget.

## Result

The post-change 200-expression EEx profile no longer contains
`call_function_shared*` or `call_function_inner`. `deep_copy_word` fell from
about 6.7% self in the prior profile to 0.7% self; the remaining copies come
from ordinary VM work.

The host was busy, so wall-clock samples are directional rather than release
numbers. Three interleaved EEx rounds showed median improvements of about 17%
at 100 expressions and 26% at 200, while 25 expressions was noisy and slower.
Two interleaved Plug.Debugger compile pairs moved from a 24.62s median to
22.33s, about 9%. Keep the change for the ownership and reduction-accounting
correction; remeasure wall time on a quiet host before updating the headline
performance baseline.
