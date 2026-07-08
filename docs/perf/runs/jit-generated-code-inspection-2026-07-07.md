# JIT generated-code inspection - 2026-07-07

## Summary

Fresh JIT dumps and fresh `perf record` runs show that `fib:fib/1` and
`rec_mutual:{mf,mg}/1` spend their generated-body time at recursion member
call boundaries. The hottest offsets are the instructions immediately after
member calls, where the generated code tests the returned status word before
continuing through the boxed X-register result path.

This confirms that the next high-value lever is not another isolated shim
cleanup. The member-to-member recursion ABI still pays for public
`(frame, ctx) -> status` calls and boxed result transfer on every recursive
edge. Follow-up A/B rejected two ABI-only variants and one full-body recursive
inlining variant. The next implementation needs an OTP-like success path that
removes the per-edge status check or boxed frame traffic without duplicating the
hot body.

## Commands

The dump path is opt-in:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit

rm -rf /tmp/dreamvm-jit-dump /tmp/dreamvm-perf-buildid
mkdir -p /tmp/dreamvm-jit-dump /tmp/dreamvm-perf-buildid

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-jit-dump \
PERF_BUILDID_DIR=/tmp/dreamvm-perf-buildid \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-jit-dump \
PERF_BUILDID_DIR=/tmp/dreamvm-perf-buildid \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36

PERF_BUILDID_DIR=/tmp/dreamvm-perf-buildid \
  perf record -F 999 -g --call-graph fp \
  -o /tmp/dreamvm-fib-jit.perf.data -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37

PERF_BUILDID_DIR=/tmp/dreamvm-perf-buildid \
  perf record -F 999 -g --call-graph fp \
  -o /tmp/dreamvm-mutual-jit.perf.data -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36
```

## Dumped Bodies

`fib:fib/1` dumped as:

- `jit_fib_fib_1_f0.clif`
- `jit_fib_fib_1_f0.bin`
- `jit_fib_fib_1_f0.meta`

The perf-map size for the finalized body was `0x868` bytes.

`rec_mutual:mf/1` dumped as:

- `jit_rec_mutual_mf_1_f0.clif`
- `jit_rec_mutual_mf_1_f0.bin`
- `jit_rec_mutual_mf_1_f0.meta`

The perf-map size for the finalized body was `0x8e0` bytes.

`rec_mutual:mg/1` dumped as:

- `jit_rec_mutual_mg_1_f1.clif`
- `jit_rec_mutual_mg_1_f1.bin`
- `jit_rec_mutual_mg_1_f1.meta`

The perf-map size for the finalized body was `0x808` bytes.

## Fresh Profile

The fresh `fib:fib/1 37` profile collected 1353 samples. Without child
aggregation, `jit_fib_1_0` accounted for 54.12% self time. The hottest
generated-code offsets were:

```text
3559 jit_fib_1_0+0x30c
1507 jit_fib_1_0+0x49b
  45 jit_fib_1_0+0x836
  45 jit_fib_1_0+0x488
```

The `+0x30c` and `+0x49b` samples land immediately after the first and second
recursive self-calls:

```text
0x307 call 0x0
0x30c test rax, rax

0x496 call 0x0
0x49b test rax, rax
```

The fresh `rec_mutual:mf/1 36` profile collected 861 samples. The hottest
member offsets were the same shape:

```text
 796 jit_mf_1_0+0x49e
 707 jit_mf_1_0+0x30b
 916 jit_mg_1_1+0x43c
 708 jit_mg_1_1+0x2a8
```

Each offset lands immediately after a member call and before the generated
code continues through the status/result path.

## Interpretation

The CLIF for these functions confirms that recursion members call colocated
functions with the public `(frame, ctx) -> status` signature. Success values
still travel through the boxed X/Y-register frame, so a recursive edge pays
the member-call ABI, status decode, frame traffic, and generated prologue /
epilogue repeatedly.

This is why earlier isolated changes were weak signals:

- Packed status return changed the return word but still left too much decode
  and wrapper work on the hot path.
- Raw Y-register fact caching preserved the boxed frame writes for unwind and
  GC coherence, so the generated body did not remove meaningful work.
- Reduction-charge reshaping did not remove the dominant member-call boundary.

## OTP Check

Local OTP source inspection in `~/github/erlang/otp/` gave useful precedent.
On x86, `erts/emulator/beam/jit/x86/ops.tab` lowers local calls to
`i_call`, `i_call_last`, and `i_call_only`. In
`erts/emulator/beam/jit/x86/instr_call.cpp`, `emit_i_call` emits
`erlang_call(resolve_beam_label(CallDest), RET)`, while `emit_i_call_only`
leaves the frame and jumps to the target. The ARM backend has the same shape:
ordinary local call uses `erlang_call`, and tail call branches.

Returns perform the reduction test in module code. The x86 and ARM call
emitters both include the comment that keeping that test in module code avoided
major dialyzer regressions. The important lesson for DREAM is that OTP's hot
local-call success path is not a public status-return ABI. It uses a normal
machine call for non-tail local calls, a branch for tail calls, and exceptional
or scheduling paths leave the straight-line success path.

## Initial Lever

The inspection first pointed at an internal raw-fixnum recursion-member ABI:

- Public entries keep the existing `(frame, ctx) -> status` ABI.
- Internal member bodies accept the same frame/context, but return a packed raw
  fixnum success value to member callers.
- Member callers consume successful raw fixnum returns directly instead of
  reloading boxed X registers.
- Budget, unwind, exception, bignum promotion, and spec-miss exits spill back
  through the existing boxed path.

This would keep the externally visible JIT contract stable while attacking the
hot recursive edge shown by the generated code and call-stack profile. The
follow-up A/B below rejected that ABI-only shape.

## Follow-up A/B

Two ABI-only follow-ups were implemented, tested, measured, and backed out.

First, internal recursion bodies returned a distinct raw-fixnum success word.
Public wrappers decoded that word back to the existing status ABI, and member
callers merged raw continuations through a Cranelift block parameter. Focused
correctness passed:

```text
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence tail_cycle
cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation
```

The wall-time A/B rejected it:

```text
fib:fib/1 37                 1.134 s -> 1.300 s
rec_mutual:mf/1 36           791.0 ms -> 812.3 ms
jit_tailchain:run/1 100000000 398.1 ms -> 391.2 ms
```

Second, hidden non-tail recursion bodies used Cranelift's `Winch` calling
convention behind public SystemV wrappers. The same focused correctness checks
passed. The A/B also rejected this shape:

```text
fib:fib/1 37                 1.177 s -> 1.261 s
rec_mutual:mf/1 36           780.6 ms -> 783.8 ms
jit_tailchain:run/1 100000000 391.2 ms -> 387.0 ms
```

Conclusion: changing the call's return word or calling convention is not
enough. That made edge removal worth testing next, but generated code and
hardware counters still have to show lower cycles, not only a smaller retired
instruction count.

## Recursive Edge Inlining A/B

The next tested candidate was one-level same-SCC non-tail member inlining. The
emitter spliced one recursive callee body into the caller and threaded callee
unwinds into the caller's existing propagation block, so the callee frame spilled
first and the caller frame spilled at `call_ip + 1`. Focused correctness passed:

```text
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo check -p dreamvm-jit-cranelift
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence tail_cycle
cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation
```

The same-source baseline had recursive inlining disabled while keeping the dump
tooling present. Hyperfine rejected the candidate:

```text
fib:fib/1 37                  1.196 s -> 1.319 s
rec_mutual:mf/1 36            791.4 ms -> 821.1 ms
jit_tailchain:run/1 100000000 395.4 ms -> 396.8 ms
```

Hardware counters explain why wall time got worse despite removing a native
edge:

```text
fib cycles          5.958B -> 6.709B
fib instructions   23.245B -> 22.391B
mutual cycles       3.998B -> 4.170B
mutual instructions 13.947B -> 13.493B
tail cycles         1.948B -> 1.949B
tail instructions   10.130B -> 10.128B
```

Generated-code dumps showed the code-footprint cost. The executable mapping for
`fib`, `rec_mutual:mf/1`, and `rec_mutual:mg/1` doubled from `0x1000` to
`0x2000`, and CLIF text roughly tripled. The candidate did less retired work,
but its layout and locality were worse enough to lose cycles.

Conclusion: full member-body duplication is not the right edge-removal shape.
The next candidate should remove the success-path status/frame cost without
growing the hot recursive body.

## Explicit Continuation SCC A/B

The successful follow-up compiled admitted non-tail recursion SCCs as one native
block graph per public entry. Instead of a recursive native call, a member
`Call` now pushes a compact continuation ID into `JitFrame.cont_stack` and jumps
to the callee label inside the same native body. `Return` pops and dispatches to
the saved continuation. Cold unwind spills the current activation, then drains
the continuation stack into the existing `UnwoundFrame` reconstruction format.

The admission is intentionally non-tail only. Existing tail-cycle fusion remains
on its separate path, and SCCs with member `CallOnly` edges fall back to the old
recursion lowering.

Focused correctness passed:

```text
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo check -p dreamvm-jit-cranelift
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence tail_cycle
cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation
```

The final A/B used a shared return dispatcher, so each BEAM `return` jumps to
one pop/dispatch block instead of duplicating that chain. Wall time:

```text
fib:fib/1 37                  1.179 s -> 978.0 ms
rec_mutual:mf/1 36            797.3 ms -> 626.4 ms
jit_tailchain:run/1 100000000 407.4 ms -> 388.8 ms
```

Hardware counters confirmed real cycle wins:

```text
fib cycles          5.9546B -> 4.8898B
fib instructions   23.2454B -> 22.1985B
mutual cycles       3.9931B -> 3.1385B
mutual instructions 13.9470B -> 13.4828B
tail cycles         1.9483B -> 1.9375B
tail instructions   10.1297B -> 10.1286B
```

The first version kept `fib` inside one `0x1000` executable mapping, but
`rec_mutual:{mf,mg}/1` grew to `0x3000` per public entry because each entry
carried the whole SCC graph once. That was still a net win, but it exposed a
code-layout cleanup for multi-member SCCs.

## Shared Fused Body Follow-Up

The follow-up keeps one-member non-tail SCCs on the direct body, so `fib` does
not pay an extra wrapper call. Multi-member non-tail SCCs now compile one shared
fused body and one public wrapper per member. Each wrapper stores its member
entry label in `JitFrame.entry_label` and calls the shared body; the shared body
dispatches once to that label, then recursive member calls stay as in-body
continuation-stack jumps.

Focused correctness passed again:

```text
cargo fmt --all
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo check -p dreamvm-jit-cranelift
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence tail_cycle
cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation
cargo build --release -p dreamvm-cli --features unsafe-jit
```

Dump shape:

```text
fib:fib/1
  jit_fib_fib_1_f0.bin              4096
  jit_fib_fib_1_f0.clif            42771

rec_mutual:mf/1
  jit_rec_mutual_mf_1_f0.bin       12288
  jit_rec_mutual_mf_1_f0.clif     118792
  jit_rec_mutual_mf_1_f1.bin        3936
  jit_rec_mutual_mg_1_f2.bin        3914
```

Against the per-entry fused-body candidate, wall time was neutral:

```text
fib:fib/1 37                  977.0 ms -> 970.2 ms
rec_mutual:mf/1 36            621.1 ms -> 617.9 ms
jit_tailchain:run/1 100000000 396.1 ms -> 404.9 ms
```

Hardware counters show the mutual cleanup removed work while leaving the
guardrails flat:

```text
fib cycles          4.8920B -> 4.8740B
fib instructions   22.1978B -> 22.1992B
mutual cycles       3.1877B -> 3.1028B
mutual instructions 13.4847B -> 13.4276B
tail cycles         1.9446B -> 1.9441B
tail instructions   10.1291B -> 10.1291B
```
