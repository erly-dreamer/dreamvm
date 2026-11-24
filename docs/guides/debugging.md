# Debugging across BEAM and Rust

DREAM provides unified polyglot stacktraces, bounded tail-call history
(`ShadowRing`), per-actor copy-on-write bytecode breakpoints that keep
unarmed processes in the Cranelift JIT, scoped process freezes with automatic
thaw leases, a Debug Adapter Protocol (`dreamvm debug dap`) server, and a
read-only Model Context Protocol (`dreamvm mcp`) triage server.

## Inspect tail-call history with `ShadowRing`

Standard BEAM tail-call optimization overwrites the caller frame, which keeps
recursive servers bounded in memory at the cost of eliding the intermediate call
trail when an unexpected message crashes a loop. DREAM solves this on demand
with `ShadowRing`: a per-actor ring of 16 initial entry frames and 48 recent
tail-call frames stored in cold actor state (`0` bytes allocated and `1` gate
test instruction when disarmed).

Arm `ShadowRing` on any live process or registered name from Erlang or Elixir:

```erlang
ok = dreamvm_debug:shadow_stack(self(), true),
%% Or customize head and tail capacities:
ok = dreamvm_debug:shadow_stack(worker_srv, #{head => 16, tail => 48}).
```

Query the captured frames at any time:

```erlang
{ok, #{armed := true, frames := Frames, dropped := Dropped}} =
    dreamvm_debug:shadow_stack(worker_srv).
```

Consecutive self-recursive (`A -> A`) and two-step mutual (`A -> B -> A -> B`)
loops collapse into bounded repeat counters instead of flooding the tail window.
When middle frames roll off between the 16 head frames and 48 tail frames, the
stitched trace inserts `{dreamvm_elided_gap, Dropped}` at the exact elision
point.

When a supervised worker crashes without `ShadowRing` armed, DREAM records its
initial call MFA in a bounded `RecentlyCrashedSet`. If the supervisor respawns
that worker within 60 seconds, the new incarnation automatically arms
`ShadowRing` so a recurring crash captures the full tail-call trail.

## Stitched four-language stacktraces

Uncaught exceptions and crash-frozen incidents (`dreamvm:incident_info/1`)
produce one continuous stitched stacktrace across Erlang (`.erl`), Elixir
(`.ex`), Gleam (`.gleam` line metadata from standard BEAM `Line` chunks),
`ShadowRing` tail-call frames, explicit `[boundary:async | service | thread | fiber]`
markers where BEAM called into Rust or Rust re-entered BEAM via same-pid
`apply`, and native Rust frames.

## Per-actor copy-on-write breakpoints and scoped freezes

Setting a line breakpoint on a module compiled with debug information builds an
instrumented copy-on-write twin on the module generation slot while leaving the
uninstrumented fast bytecode and Cranelift JIT code untouched for unarmed
processes:

```erlang
{ok, VerifiedLine} = dreamvm_debug:breakpoint(my_worker, 42, true),
ok = dreamvm_debug:arm_break(TargetPid, true).
```

Only actors armed with `arm_break(Pid, true)` step into the instrumented
copy-on-write bytecode; sibling actors executing the same module continue at
full JIT speed.

When inspecting live actors, `dreamvm_debug:freeze/2,3` supports three explicit
freeze scopes with a mandatory auto-thaw lease (120 seconds by default) so an
abandoned debugger session never wedges a production cluster:

- `process`: suspends only the target process;
- `tree`: suspends the target and its linked supervision descendants;
- `node`: rejected on production nodes without `+D`, returning
  `{error, {dev_mode_required, Hint}}` and recording a guardrail event in
  `dreamvm_debug:guardrails/0`.

Release a lease early with `dreamvm_debug:thaw(LeaseId)`.

## Editor debugging (`dreamvm debug dap`) and agent triage (`dreamvm mcp`)

Launch the Debug Adapter Protocol server over stdio or loopback TCP for VS Code,
Neovim (`nvim-dap`), Zed, or Helix:

```console
$ dreamvm debug dap --pa _build/dev/lib/my_app/ebin
$ dreamvm debug dap --listen 127.0.0.1:4711
```

For automated incident triage over snapshots or live nodes, `dreamvm mcp` serves
DREAM's four-surface MCP interface over stdio (read-only by default unless
`--allow-mutating` is passed):

```console
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

Every tool advertises `capability` (`read_only` or `mutating`), `runtime_cost`
(`o1`, `bounded_scan`, or `isolated_sim`), `payload_class`, and `next_verbs`
guidance, alongside the compaction-resilient `dreamvm://session/summary`
resource (`<= 2 KiB`).

## Static spec verification and live `top` triage

Check cross-module `-spec` / `@spec` and `-behaviour` / `@behaviour` contracts
across compiled `.beam` artifacts with `dreamvm check --specs` (adding `--stamp`
to mark verified modules on disk):

```console
$ dreamvm check --specs --stamp
```

Use `dreamvm top` (or `dreamvm:top/0,1` inside the VM) to rank live processes
by reductions, combined VM plus Rust heap bytes, or mailbox depth, and pass
`#{budget => {max_queue, N}}` to `trace:session_create/3` when tracing busy
production actors so excessive events drop safely with `{dropped, Count}` read
from `trace:info/3`.

## Related guides

- [Observability](observability.md) for `FlightRing`, `IncidentId`, wait
  profiles, `#[derive(Inspect)]`, and tiered CBOR snapshots.
- [Deterministic simulation](deterministic-simulation.md) for reproducing and
  shrinking multi-node race conditions with `dreamvm test --sim`.
