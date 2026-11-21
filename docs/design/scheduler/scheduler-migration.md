# Process placement and scheduler binding

Status: Current.

A process runs on one scheduler shard at a time. Spawning places it, and
`process_flag(scheduler, N)` can move it to another shard between its turns.
DREAM does not otherwise rebalance or steal processes. The
[multi-scheduler runtime](multi-scheduler-runtime.md) covers shard topology and
delivery, and the [actor scope](../../crates/dreamvm-core-actor.md) covers the
directory that routes signals.

## Placement

A pid is `(scheduler, generation, index)` in `PidSlotDirectory`. An unbound
spawn reserves the pid round robin across the shards. A spawn with
`{scheduler, N}` (`spawn_opt`, `spawn_request`) reserves it on shard `N - 1`,
and the child starts bound to `N`. As in `erts_parse_spawn_opts`
(`erl_process.c`), `N` must be a small integer from 0 to the configured
scheduler count, and 0 means unbound. A bound child of an offline scheduler is
valid but does not run until that scheduler is online.

## Moving a bound process

`process_flag(scheduler, N)` (`bif.c`) validates `N` the same way, records the
binding and returns the previous one. When `N` names a scheduler other than the
one running the caller, OTP yields (`ERTS_BIF_YIELD_RETURN_X`) and the caller
returns from the call on the new scheduler. DREAM ends the caller's turn the
same way. When the turn ends in a yield, the shard takes the process out of
its slots and posts the whole `Actor` to the destination shard's immigrant
inbox. `erlang:system_info(scheduler_id)` then reports `N`. Unbinding with 0
leaves the process where it runs.

Only plain BEAM processes move. A Rust process running BEAM code, which is
attached to its scheduler, records the binding and stays. So does a process
with a receive timeout armed on the shard's timer wheel. Neither can happen
in a yield that follows `process_flag/2`.

## Routes and signals in flight

A pid keeps its numbers after a move, so distribution, aliases and every
holder of the pid stay valid. Its `PidSlot` holds the route: the shard running
the process and its index there. Every signal path (`send_signal`, alias
signals and alias exits) first queues the signal on the slot's inbox and then
reads the route to decide which shard to notify. A shard adopting a process
sets the route before it checks the slot's inbox. Both sides use sequentially
consistent fences, so for any signal either the adopter finds it during
adoption or its sender reads the new route. No signal waits on a shard that no
longer runs its target.

The adopter seats the process at the pid's own index when the pid names that
shard, and otherwise at a guest index reserved from its directory. No pid is
issued for a guest index while the guest holds it, and the index is freed when
the process exits or moves on. A stale notification can still reach the old
shard. It then finds an empty or reused index and only drains whatever process
is there now. The slot's dirty mark records which shard's list holds it, so a
mark left by such a notification never stops the new owner from being
notified.

Per-sender order holds across moves. Signals already folded into the mailbox
travel with the `Actor`, and later ones wait in the slot's FIFO inbox until
the adopter drains it. Process-wide timers (`erlang:send_after/3`,
`erlang:start_timer/3`) address the pid and arrive like any other signal.

## Online changes

A process bound to an offline scheduler waits until that scheduler is online
again, as on OTP. Unbound processes on an offline scheduler keep running there,
where OTP would migrate them; `docs/reference/otp-parity-gaps.md` lists this.

## Verification

`dream_scheduler_binding_diff` compares the following against pinned OTP:

- bind, rebind and unbind replies and the scheduler the caller runs on;
- the `badarg` verdicts;
- `spawn_opt` and `spawn_request` binding;
- offline parking;
- a receiver moving across four schedulers under a concurrent sender: every
  message arrives once and in order, with the sender's `DOWN` last;
- a name, an alias, a timer, an exit signal and a monitor reaching a moved
  process.

`dream_trace_builtin_module_diff` covers file tracers whose caller has moved,
and `dream_debugger_inspection_diff` covers inspecting a moved process.
