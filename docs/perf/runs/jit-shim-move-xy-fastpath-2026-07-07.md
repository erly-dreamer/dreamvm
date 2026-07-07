# JIT shim Move X-to-Y fast path, 2026-07-07

## Summary

The fresh post-W26 `fib` and `mutual` profiles showed non-tail recursion still
paying for generic `Move X -> Y` ownership machinery around saved fixnum
intermediates. The visible cost was split across `shim_move_x_y`,
`Term::clone`, and `Term::drop`.

The landed change keeps generated code compact and moves the no-ownership case
into `shim_move_x_y`. If the source X word and overwritten Y word are both
immediates, the shim copies the raw tagged word directly. If either word is
boxed or cons, the shim uses the existing clone plus assignment path so heap
ownership and destructor behavior stay unchanged.

## Rejected Shapes

Two generated-code variants were measured first and rejected:

- Inline immediate-safe `Move X -> Y` in Cranelift codegen regressed
  `fib:fib/1 35` by roughly 5 percent.
- Inline fixed-frame allocate/deallocate paths also regressed. Allocate-only
  still lost roughly 6 percent on `fib:fib/1 35`; deallocate checks made the
  combined version worse.

Those shapes increased hot generated-body size and branch work enough to erase
the shim savings. Keeping the fast path inside the Rust shim avoided that code
growth while still removing clone/drop work for immediate moves.

## Focused A/B

Baseline was the saved post-W26 frame-pointer release binary. The fast binary
was rebuilt from this change with the same frame-pointer mode.

Short smoke:

| workload | base | shim-move-xy | result |
|----------|-----:|-------------:|--------|
| `fib:fib/1 35` | 477.9 ms | 465.4 ms | 1.03x +/- 0.09 |
| `rec_mutual:mf/1 32` | 141.1 ms | 143.1 ms | neutral, noisy |

Profile-sized inputs:

| workload | base | shim-move-xy | result |
|----------|-----:|-------------:|--------|
| `fib:fib/1 37` | 1.220 s | 1.168 s | 1.05x +/- 0.07 |
| `rec_mutual:mf/1 36` | 815.8 ms | 804.0 ms | 1.01x +/- 0.01 |

## Profile Delta

Command:

```bash
perf record -m 128 -e task-clock:u -F 999 --call-graph fp \
  -o /tmp/dreamvm-shim-move-xy-fib.data -- \
  /tmp/dreamvm-shim-move-xy-fast run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37
```

Post-change top symbols:

| self | symbol |
|-----:|--------|
| 47.46% | `jit_fib_1_0` |
| 3.85% | `dreamvm_jit_cranelift::shims::shims_impl::shim_move_x_y` |
| 3.71% | `dreamvm_interp::Dispatcher<P>::run_slot` |
| 3.63% | `dreamvm_sched::run_loop::<impl dreamvm_sched::Scheduler>::run_one` |
| 3.20% | `dreamvm_term::tagged::view` |
| 2.33% | `<dreamvm_term::term::Term as core::ops::drop::Drop>::drop` |
| 2.11% | `<dreamvm_term::term::Term as core::clone::Clone>::clone` |
| 2.03% | `dreamvm_jit_cranelift::shims::shims_impl::shim_deallocate` |

Compared to the fresh pre-change `fib:fib/1 37` profile, `Term::drop` fell from
5.60% to 2.33%, and `Term::clone` fell from 4.22% to 2.11%. `shim_move_x_y`
remains visible because the call boundary is still there, but the expensive
ownership work inside it is lower.

## Validation

- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
