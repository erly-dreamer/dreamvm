# Phoenix.Tracker / Presence heartbeat crash -- root cause + fix (2026-06-14)

## Headline

The single-node `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1`
that blocked Presence under the load rig was **NOT** a maps-enumeration bug and
**NOT** a corrupted Tracker State. It is a **DREAM interpreter bug**: when a
closure is **tail-called into a higher-order BIF** (`maps:merge_with/3`, reached
via `call_ext_only`), and the closure is defined in a **different module** than
the calling process's home module, DREAM resumed the closure body against the
**wrong module's instruction stream**. The closure either returned garbage or
faulted the interpreter (`InstructionPointerOutOfRange`).

The fix is one match arm in `crates/dreamvm-interp/src/lib.rs`
(`Dispatcher::run`). Landed in this lane. Presence load rig goes from
`errors=14, FAIL` to `errors=0, PASS` end-to-end.

## The deceptive stack

The live crash (captured from the rig's DREAM daemon log, MODE=presence):

```
** (FunctionClauseError) no function clause matching in
   Phoenix.Tracker.State.down_replicas/1
   Phoenix.Tracker.State.down_replicas({nonode@nohost, 1781456652219825})
   state.ex:667: Phoenix.Tracker.State.down_replicas/1
   state.ex:76:  Phoenix.Tracker.State.clocks/1
   clock.ex:86:  Phoenix.Tracker.Clock."-inlined-__info__/1-"/1
   delta_generation.ex:34: Phoenix.Tracker.DeltaGeneration.do_push/4
   shard.ex:549: Phoenix.Tracker.Shard.push_delta_generation/2
   shard.ex:170: Phoenix.Tracker.Shard.handle_info/2     (:heartbeat)
```

Two things make this stack **internally impossible** in OTP, which is the tell
that it is a dispatch bug, not application logic:

1. `DeltaGeneration.do_push/4` (delta_generation.ex:34) calls
   `State.merge_deltas/2`, **not** `clocks/1`. (Confirmed by `beam_disasm`:
   `do_push` emits `call_ext 2 {State, merge_deltas, 2}`.)
2. `Phoenix.Tracker.Clock."-inlined-__info__/1-"/1` is a compiler-generated
   inlined helper (the LAST function in `Clock.beam`, entry label 78). It does
   not call `State.clocks/1`. Its appearance is a **misattributed/fabricated
   stack frame** -- the symptom of decoding an `ip` against the wrong module.

Note also: `{nonode@nohost, vsn}` is NOT a corrupted struct. Phoenix builds the
Tracker State with `State.new(Replica.ref(replica), shard_name)`
(shard.ex:139), and `Replica.ref/1` returns `{name, vsn}`. So the State's
`replica` field is legitimately a `{node, vsn}` tuple. `down_replicas/1` was
simply handed the State's `replica` value because the wrong code ran.

## The mechanism (proven, not guessed)

`merge_deltas/2` tail-calls `Phoenix.Tracker.Clock.lowerbound/2` /
`upperbound/2`. Each of those is, verbatim (clock.ex:63-72):

```elixir
def lowerbound(c1, c2), do: Map.merge(c1, c2, fn _, v1, v2 -> min(v1, v2) end)
```

Compiled (`beam_disasm` of `Clock.lowerbound/2`):

```
test_heap {alloc,[..{funs,1}]} 2
make_fun3 {Clock, '-lowerbound/2-fun-0-', 3}, ...   ; closure, module = Clock
call_ext_only 3 {Map, merge, 3}                      ; TAIL call into the HO BIF
```

`Map.merge/3` -> `maps:merge_with/3`, a DREAM higher-order BIF that, when keys
collide, invokes the combiner closure via `setup_closure_entry` + the
`BifReturn::ApplyFunCall` trap/resume substrate.

`setup_closure_entry` correctly resolves the closure's defining module (`Clock`)
from `module_table` and sets `process.dispatch_module = Some(Clock)` and
`process.ip = <Clock's fun-label offset>`. The next slot's `Dispatcher::new`
takes `dispatch_module` as `cur_module`, so the closure body decodes against
`Clock`. That is the contract.

The bug is in the **tail** path. `merge_with` is reached via `call_ext_only`
(tail), so it runs through `ho_tail_apply_fun_call`, which pops the caller frame
and **restores `cur_module` to the caller's module** before returning
`InterpError::ApplyFunRequested`. That error then unwinds through
`Dispatcher::run`'s generic terminal arm:

```rust
Err(e) => {
    self.process.dispatch_module = Some(Arc::clone(&self.cur_module)); // <-- clobber
    return Err(e);
}
```

This **overwrote the `dispatch_module` that `setup_closure_entry` had just set**
to `Clock`, replacing it with the caller's module. The next slot then ran the
closure body's `ip` (a `Clock` offset) against the caller's (shorter / different)
instruction array -> out-of-range fault, or a jump into an unrelated function
(`module_info`, the inlined `__info__` helper) -> garbage / `FunctionClause`.

Why `Enum.reduce`-based HO BIFs (`dominates?`/`dominates_or_equal?`) did NOT
crash: those run via `maps:fold`/`lists` through the **regular CallFun dispatch
path** (the closure body is entered by `CallFun`, which switches `cur_module`
in-line), not the BIF-internal `setup_closure_entry`+`ApplyFunCall` substrate.
Only `merge_with` / `intersect_with` / fun-order `iterator/2` use the trap path
(see `crates/dreamvm-bif-maps/src/higher_order.rs`). And only the **tail** call
form clobbers, because only `ho_tail_apply_fun_call` restores `cur_module` to
the caller. Non-tail (`call_ext`) leaves `cur_module` unchanged, so the
clobber was a no-op there.

## Reproductions (all real `.beam` on a real DREAM node)

Driven with `dreamvm-cli run`, code path = the rig's exact OTP 29.0.1 +
Elixir 1.20.0-rc.6 + phoenix_pubsub ebins. Each ran on OTP first to pin the
expected value, then on DREAM.

1. **Full rig**: `MODE=presence` against the DREAM daemon -- reproduced the
   exact `down_replicas({nonode@nohost, vsn})` crash in `dream.log`
   (`Presence_shard0` heartbeat). The complete decoded crash + State dump is the
   primary evidence.
2. **`merge_deltas` direct** (`md_repro`): `State.merge_deltas(Gen, Delta)` with
   the exact delta shapes from the live State dump -> the same crash, with no
   scheduler / GC / concurrency.
3. **`Clock` isolation** (`probe2`): `Clock.dominates?/2` and
   `dominates_or_equal?/2` work (Enum.reduce path); `Clock.lowerbound/2` and
   `upperbound/2` fault `InstructionPointerOutOfRange` (merge_with path).
4. **Minimal 2-module** (`funmod` + `caller2` / `funinfo`): a plain-Erlang
   closure defined in module A, tail-called into `maps:merge_with/3`, invoked
   from module B. OTP returns the element-wise min; DREAM faulted
   `caller2:module_info(...)`. This is the irreducible repro -- no Phoenix, no
   Elixir, no maps internals.

`maps:merge_with` invoked with a closure defined **in the same module** as the
process home worked fine (`minfun:lb`) -- the bug needs `closure.module !=
home.module`, which is exactly the Clock-in-merge_deltas case.

## The fix (landed, single crate)

`crates/dreamvm-interp/src/lib.rs`, `Dispatcher::run`: add an arm BEFORE the
generic `Err(e)` save-arm that returns `ApplyFunRequested` **without** touching
`dispatch_module` (it was already set correctly by `setup_closure_entry`):

```rust
Err(e @ InterpError::ApplyFunRequested { .. }) => {
    return Err(e);
}
Err(e) => {
    self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
    return Err(e);
}
```

Risk: low. The change narrows ONE error variant out of a "save resume module"
heuristic; for `ApplyFunRequested` the resume module is owned by
`setup_closure_entry`, never by the generic save. All other variants (`Yielded`,
`WaitingForMessage`, exceptions, ...) are unchanged.

## Regression test (failing-before-fix verified)

- Fixtures: `cross_module_ho_fun_callee.erl` (the closure + tail-call into
  `maps:merge_with/3`) and `cross_module_ho_fun_caller.erl` (the entry module),
  committed `.beam` via `cargo xtask gen-fixtures`, registered in
  `dreamvm-test-fixtures`.
- Test: `crates/dreamvm/tests/cross_module_ho_fun.rs` --
  `min_clock(#{a=>5,b=>9}, #{a=>3,b=>1})` must return `{3, 1}`. Reverting the
  fix makes it fault `cross_module_ho_fun_caller:module_info` (proving the test
  exercises the bug); restoring it passes.

## Verification

- `cargo test -p dreamvm-interp -p dreamvm-sched -p dreamvm-bif-maps`: all green.
- `cross_module_try_apply` (existing closure/apply test): green.
- Rig `MODE=presence`: `errors: DREAM=0`, verdict PASS, OVERALL PASS (was 14
  errors / FAIL).
- `just gate`: clean.

## Follow-ups (separate)

- The fabricated `Clock."-inlined-__info__/1-"/1` stack frame on the original
  crash is a stack-trace fidelity smell that only surfaced because of this bug;
  with the bug fixed there is no wrong-module decode to misattribute. No
  separate action needed, but if a future cross-module dispatch bug appears, the
  misattributed-frame shape is a useful tell.
