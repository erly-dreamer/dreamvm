# Debugging across BEAM and Rust

Debugging a concurrent polyglot system usually hits three hard walls:
tail-recursive server loops overwrite their own call frames before a crash,
breakpoints slow down every process running the same module, and pausing a
live node risks freezing production traffic. DREAM addresses each of these
directly across Erlang, Elixir, Gleam, and Rust.

## Recover lost tail-call history (`ShadowRing`)

In BEAM languages, long-lived servers use tail recursion so their stacks stay
small. Because each tail call reuses the caller's stack frame, an unexpected
message that crashes a loop normally leaves only the final frame, hiding the
sequence of states that led there.

DREAM solves this on demand with `ShadowRing`, a bounded per-process trail of
16 initial entry frames and 48 recent tail-call frames that stays off by
default so normal execution pays no allocation cost.

Arm `ShadowRing` on any live process or registered name from Erlang
(`dreamvm_debug`) or Elixir (`DreamVM.Debug`):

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
loops collapse into bounded repeat counters instead of flooding the window.
When middle frames roll off between the head and tail windows, the trace
inserts `{dreamvm_elided_gap, Dropped}` at the exact elision point.

When a supervised worker crashes without `ShadowRing` armed, DREAM remembers
its initial call MFA in a bounded `RecentlyCrashedSet`. If the supervisor
restarts that worker within 10 minutes, the new incarnation arms `ShadowRing`
automatically so the next crash includes the retained trail.

## Read stitched four-language stacktraces

When a request crosses from Phoenix or Erlang into a Rust service and back into
BEAM, separate language stacktraces force you to correlate failures by hand.
In DREAM, the stacktrace of an uncaught exception is one continuous stitched
trace across Erlang (`.erl`), Elixir (`.ex`), Gleam (`.gleam` line metadata
from standard BEAM `Line` chunks), `ShadowRing` tail-call frames, explicit
`[boundary:async | service | thread | fiber]` markers at each Rust/BEAM
crossing, and native Rust frames. Read it where the exception is reported: the
crash report in the log, the `{'EXIT', Pid, Reason}` or `'DOWN'` reason, or a
`try ... catch Class:Reason:Stack` in your own code.
`dreamvm:incident_info/1` returns the incident's crashed pid, exit reason,
causal context, and recent senders, not a stacktrace. To inspect a live node,
use `dreamvm top --node NODE`.

## Isolate breakpoints and bound process freezes

Setting a traditional module-wide breakpoint forces every process running that
module out of compiled code, turning a busy server sluggish while you debug one
request. In DREAM, setting a line breakpoint builds an instrumented
copy-on-write version of the module while leaving the fast bytecode and
Cranelift JIT code untouched for unarmed processes:

```erlang
{ok, VerifiedLine} = dreamvm_debug:breakpoint(my_worker, 42, true),
ok = dreamvm_debug:arm_break(TargetPid, true).
```

Only processes armed with `arm_break(Pid, true)` step into the instrumented
copy-on-write bytecode; sibling processes executing the same module continue at
full JIT speed.

When pausing live actors to inspect state, an abandoned debugger session must
not leave a node wedged. `dreamvm_debug:freeze/2,3` requires an explicit scope
and enforces an automatic thaw lease (120 seconds by default):

- `process`: suspends only the target process.
- `tree`: suspends the target and its linked supervision descendants.
- `node`: rejected on production nodes started without `+D`, returning
  `{error, {dev_mode_required, Hint}}` and recording a guardrail event in
  `dreamvm_debug:guardrails/0`.

Release a freeze lease early with `dreamvm_debug:thaw(LeaseId)`.

## Debug from an editor, CLI, or AI triage agent

DREAM bundles interactive and offline debugging commands under `dreamvm debug`
and `dreamvm mcp`:

- **Editor debugging (`dreamvm debug dap`):** runs a Debug Adapter Protocol
  server over stdio or loopback TCP for VS Code, Neovim (`nvim-dap`), Zed, or
  Helix:

```console
$ dreamvm debug dap --pa _build/dev/lib/my_app/ebin
$ dreamvm debug dap --listen 127.0.0.1:4711
```

- **Export, replay, and bisect incidents (`dreamvm debug {export, replay, bisect}`):**
  extract an incident bundle from a crashdump file, step through a recorded
  `.sim.cbor` trace interactively with `dreamvm debug replay --interactive`,
  or bisect a failing simulation across git history with `dreamvm debug bisect`.
  When passing a custom `--command`, run `dreamvm test --sim --replay` (which
  exits `1` when the failure recurs and `0` when fixed; add `--json` and check
  `failure_reason` alongside `reproduced` if you need to match one specific
  failure mode; the reason is the Erlang term as `~p` prints it, for example
  `uncaught_exception:{{boom,"x"},[...]}`) and map compile errors to exit `125`
  so unbuildable commits are skipped. Omit `--command` and pass `--pa` to use `bisect`'s built-in trace
  replay probe directly:

```console
$ dreamvm debug export 1 --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm debug replay --interactive --pa _build/test/lib/my_app/ebin incident.sim.cbor
$ dreamvm debug bisect --good "$GOOD_SHA" --bad HEAD --scenario incident.sim.cbor \
    --command 'rebar3 compile || exit 125; dreamvm test --sim --pa _build/default/lib/my_app/ebin --replay "$DREAMVM_BISECT_SCENARIO"'
```

  Replay starts the recorded scenario's entry function, so the `--pa`
  directories must contain the entry module and that module must export the
  entry function with no arguments (`Module:Function/0`). Otherwise replay
  stops before running anything and names the missing module or export.

- **Agent triage (`dreamvm mcp`):** serves DREAM's four-surface Model Context
  Protocol interface over stdio (read-only by default unless `--allow-mutating`
  is passed):

```console
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

Every MCP tool advertises `capability` (`read_only`, `mutating`, or
`requires_grant`), `runtime_cost` (`o1`, `bounded_scan`, `heavy_slack_gated`,
or `stop_the_world`), `payload_class`, and `next_verbs` guidance, alongside
the compact `dreamvm://session/summary` resource (`<= 2 KiB`).

## Static spec checks and live triage

Verify cross-module `-spec` / `@spec` and `-behaviour` / `@behaviour` contracts
across compiled `.beam` artifacts with `dreamvm check --specs` (adding
`--stamp` to mark verified modules on disk), and check Rust boundary lints with
`dreamvm check --lint`:

```console
$ dreamvm check --specs --stamp
$ dreamvm check --lint
```

Use `dreamvm top` (or `dreamvm:top/0,1` inside the VM) to rank live processes
by time spent executing, combined VM plus Rust heap bytes, or mailbox depth.

## Related guides

- [Observability](observability.md) for `FlightRing`, `IncidentId`, wait
  profiles, `#[derive(Inspect)]`, and `dreamvm inspect crashdump`.
- [Deterministic simulation](deterministic-simulation.md) for reproducing and
  shrinking multi-node race conditions with `dreamvm test --sim`.
- [Deterministic simulation example](../../examples/12-deterministic-sim-and-chaos/README.md)
  and [Single-binary operations example](../../examples/13-single-binary-and-ops/README.md).
- [CLI reference](../reference/dreamvm-cli.md) for all `dreamvm debug` and
  `dreamvm check` flags.
