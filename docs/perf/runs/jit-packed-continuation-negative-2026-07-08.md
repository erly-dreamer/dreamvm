# JIT packed typed continuation rejection, 2026-07-08

## Question

Can fused non-tail recursion reduce continuation-stack traffic by packing the
typed continuation id and raw saved payload into one native word?

## Candidate

The candidate stored `(payload << 3) | id` in the typed fused-recursion
continuation stack. Pop and cold materialization unpacked the word; native
resume wrote the same packed form. Admission was capped to continuation ids
that fit in three bits.

Focused correctness checks passed:

- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run --test reduction_accounting --test equivalence --test recursion_fairness`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`

## Wall Time

Interleaved release A/B, 9 rounds:

| Row | Baseline min | Baseline median | Candidate min | Candidate median |
| --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | 411 ms | 414 ms | 404 ms | 413 ms |
| `rec_mutual:mf/1 36` | 251 ms | 256 ms | 255 ms | 268 ms |
| `jit_tailchain:run/1 100000000` | 388 ms | 389 ms | 386 ms | 402 ms |

## Counters

Single focused `perf stat` rows:

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 2.0159B | 6.8761B | 1.2089B | 3.8028M |
| `fib:fib/1 37` | candidate | 1.9999B | 7.3389B | 1.2082B | 2.9924M |
| `rec_mutual:mf/1 36` | baseline | 1.2102B | 4.5224B | 0.7845B | 1.8853M |
| `rec_mutual:mf/1 36` | candidate | 1.2278B | 4.8148B | 0.7828B | 1.8663M |
| `jit_tailchain:run/1 100000000` | baseline | 1.9269B | 10.0658B | 1.6888B | 0.9882M |
| `jit_tailchain:run/1 100000000` | candidate | 1.9287B | 10.0677B | 1.6894B | 1.1249M |

## Decision

Reject.

The packed word reduced stack slots, but Cranelift still had to emit the shift,
or, mask, and unpack work on the hot continuation path. The mutual row made the
cost visible: retired instructions rose by about 6.5% and cycles got worse.

Do not resume this exact packed-continuation-word shape unless generated-code
inspection proves the pack and unpack work moved cold or disappeared entirely.
The next useful work is generated control-flow or scheduler slot-boundary cost,
not another compact-stack encoding.
