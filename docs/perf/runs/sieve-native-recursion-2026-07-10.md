# Sieve native recursion mode: Y-register cons + non-member call-out, 2026-07-10

Lane S (wave-3 #22). Lever: admit the sieve shape into the fused native
recursion path so the deep tail runs native + burst-bounded instead of the
`call_function` bounce (the ~63x N=16000 wall cliff). Two diagnosed rejections
(lane R's `deep-recursion-unwind-spill-2026-07-10.md`), landed as two
increments, plus the third Y-register touchpoint the disassembly exposed.

## The sieve shape (OTP 29.0.1 `+to_asm`)

```
sieve/1 (label 5):
  is_nonempty_list x0 -> Lbase
  allocate 1
  get_list  {x,0},{y,0},{x,0}   % P -> Y0 (saved across the recursive call), Rest -> X0
  move      {y,0},{x,1}         % P -> X1 (the divisor arg)
  call      2 {f,12}            % helper(Rest, P) -> X0   NON-MEMBER call-out
  call      1 {f,5}             % sieve(filtered) -> X0   self (member) call
  test_heap 2
  put_list  {y,0},{x,0},{x,0}   % [P | result] -> X0
  deallocate 1
  return
```

Three recursion-mode touchpoints, not two: `get_list` with a **Y destination**,
`put_list` with a **Y source**, and the **non-member `Call`** to the
compiler-generated list-comprehension helper `-sieve/1-lc$^0/1-0-/2`. The helper
is compiled by the existing filter-rem shim (`compile_list_filter_rem_ne_zero`,
2026-07-08) as a single-shot native function (OK / deopt, never a mid-flight
unwind/yield).

## Increment (a): Y-register get_list / put_list in recursion mode

- `get_list`: the packed `(hd<<32)|tl` destination encoding gained a per-field
  Y flag (top bit); `shim_get_list` routes each write to X or Y via a new
  drop-safe `y_write`. Y **source** stays rejected (`encode_cmp_operand` can't
  address a Y source).
- `put_list`: head/tail now encode via `encode_process_operand` (Y-source
  capable; byte-identical to `encode_cmp_operand` for X/literal), and the shim's
  `decode_operand` already reads Y. Y **dest** stays rejected.
- `unsupported_name` admits exactly the two Y directions the shims support. The
  change is shared by the leaf and recursion paths; both lower Y correctly.

Proof: fixture `rec_saved_y` (`copy([H|T]) -> [H | copy(T)]`) -- sieve's saved-P
shape minus the helper. `compile_and_run` compiles it in recursion mode and
byte-matches the interpreter across native and deep-unwind list lengths;
`recursion_live` drives deep `copy` under the full hook (unwind + reconstruct
the saved-Y frame thousands of times), byte-matching the interpreter + identity.

## Increment (b/c): non-member single-shot call-out + sieve end-to-end

Two pieces:

1. `recursion_scc` now restricts the forward-reachable BFS set to the head's
   TRUE strongly-connected component (functions from which the head is reachable
   BACK, `scc_members_reaching_head`). A one-way callee -- the helper, which
   sieve calls but which never calls sieve -- is no longer a false member (its
   cold `call_ext_only erlang:error/1` was what rejected the whole SCC).
2. `recursion_admit` admits a non-member `Call`. `compile_function_with_ext`
   plans the call-out callees (`plan_recursion_call_outs`): each is compiled +
   owned, gated SINGLE-SHOT (`callee_is_single_shot`: the filter-rem shim, or a
   plain non-recursive leaf with no self-tail backedge). If any target is not
   single-shot, recursion mode is abandoned and the head falls through to the
   leaf path (a bouncing self-call, the prior behaviour) -- no regression.
3. The recursion-mode `Call` handler lowers a non-member call as a native call
   over the shared frame. Budget-spent (interpreter yields at the call boundary)
   AND a callee deopt both branch to the shadowed per-instruction unwind block,
   spilling THIS activation at `resume_ip = call_ip` + draining the continuation
   stack, so the interpreter re-executes the whole call -- the standard
   guard-failure deopt, hence reduction- and result-correct.

## Rows (release cli, `perf stat instructions:u`, box busy)

| N | main baseline (ins) | lane-S (ins) | delta | primes (== OTP) |
| ---: | ---: | ---: | ---: | ---: |
| 8000 | 348.0M | 350.6M | +0.7% (already native) | 1007 |
| 12000 | 5.01B | 3.40B | -32% | 1438 |
| 16000 | 7.23B | 4.09B | -43% | 1862 |

Byte-match vs OTP 29.0.1 confirmed at N=8000 / 16000 / 100000 (1007 / 1862 /
9592 primes, exact list equality).

Controls (shared recursion codegen -- must not regress):

| workload | baseline (ins) | lane-S (ins) | delta |
| --- | ---: | ---: | ---: |
| fib(37) | 3,531.1M | 3,532.3M | +0.03% (noise) |
| rec_mutual:mf(40) | 15,203.3M | 15,207.7M | +0.03% (noise) |

## Correctness gates

- `equivalence` (45), `reduction_accounting` (75), `recursion_fairness` (1),
  `compile_and_run` (46, +2: saved-Y cons, sieve call-out), `recursion_live` (1,
  +copy +sieve deep under the hook) all green.
- sieve release stack-overflow regression (`sieve_stack_overflow`) unchanged --
  the bounce-depth guard still bounds depth; native mode raises throughput, the
  cap/burst still spill.

## Not done / follow-up

- The residual cliff (N=16000 still 4.09B, not near-linear) is the helper's
  8192-cell deopt: the first few filters over LONG candidate lists exceed
  `FILTER_REM_NE_ZERO_MAX_CELLS`, deopt, and run interpreted. Raising the cap
  trades scheduler fairness (one shim call, no mid-scan yield) for sieve
  throughput -- a filter-shim (2026-07-08 lane) decision, not this lane's.
- BREAKTHROUGH WATCH: the Y-reg + single-shot call-out combination is the
  general shape of body recursion with saved state + a helper call. The proper
  SCC restriction + call-out planning generalise to any such head; quantifying
  the OTP-stdlib fraction it would admit is a wave-4 lever (not implemented).
