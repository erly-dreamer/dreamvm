# Time travel and forensics

When a worker crashes and its supervisor starts a replacement, use a
snapshot to inspect the failed worker's recent messages and state changes.
You'll replay a checkout that was asked to confirm more items than it
reserved, then run the same exchange against a fix.

If you already have a DREAM CBOR dump, start at
[Find the checkout incident](#find-the-checkout-incident). To make a small
incident of your own, choose one of the two modules below and save it in
an empty directory. In both modules, `capture/0` (the `/0` suffix means it
takes no arguments) arms the live diagnostics before calling `submit/0`,
leaving `submit/0` clean for the simulator to call directly. For Erlang, save
`checkout.erl`.

```erlang
-module(checkout).
-export([capture/0, submit/0]).

capture() ->
    ok = dreamvm_debug:shadow_stack(self(), true),
    ok = dreamvm_debug:arm_lineage(self(), true),
    {ok, _} = dreamvm:context(<<"checkout">>),
    submit().

submit() ->
    Worker = self(),
    spawn(fun() -> Worker ! {reserve, 1}, Worker ! {confirm, 2} end),
    loop(0).

loop(Reserved) ->
    receive
        {reserve, N} -> loop(Reserved + N);
        {confirm, N} when N =< Reserved -> ok;
        {confirm, N} -> erlang:error({short_reservation, Reserved, N})
    end.
```

For Elixir, save `checkout.ex`. The two sends come from one process, so the
worker receives the reservation before the confirmation in either version.
`:erlang.error/1` raises the tuple itself, so the crashdump records the
same Erlang reason, `{short_reservation, 1, 2}`, for both workers.

```elixir
defmodule Checkout do
  def capture do
    :ok = DreamVM.Debug.shadow_stack(self(), true)
    :ok = DreamVM.Debug.arm_lineage(self(), true)
    {:ok, _} = DreamVM.context("checkout")
    submit()
  end

  def submit do
    worker = self()

    spawn(fn ->
      send(worker, {:reserve, 1})
      send(worker, {:confirm, 2})
    end)

    loop(0)
  end

  defp loop(reserved) do
    receive do
      {:reserve, n} -> loop(reserved + n)
      {:confirm, n} when n <= reserved -> :ok
      {:confirm, n} -> :erlang.error({:short_reservation, reserved, n})
    end
  end
end
```

In the terminal, compile the module you chose and start it under a monitor.
The monitor lets another process wait for the worker's exit and save a
snapshot while the VM is still up. These Erlang commands also set the
module name and compiled file for the replay commands below.

```sh
dreamvm erlc +debug_info checkout.erl
MODULE=checkout
BEAM=checkout.beam
dreamvm erl -noshell -pa . -eval "
  {Pid, Ref} = spawn_monitor(checkout, capture, []),
  receive {'DOWN', Ref, process, Pid, _} -> ok end,
  ok = dreamvm:snapshot(#{'path' => <<\"checkout.dump.cbor\">>, tier => full}),
  halt()."
```

For Elixir, the compiled module name includes the `Elixir.` prefix.
Use `dreamvm elixirc` here so the compiler can see `DreamVM.Debug` and
`DreamVM`. Stock `elixirc` works for ordinary Elixir modules and needs
those modules on its code path to check the calls in this example.

```sh
dreamvm elixirc checkout.ex
MODULE=Elixir.Checkout
BEAM=Elixir.Checkout.beam
dreamvm elixir -pa . -e '
  {pid, ref} = spawn_monitor(&Checkout.capture/0)
  receive do
    {:DOWN, ^ref, :process, ^pid, _} -> :ok
  end
  :ok = DreamVM.snapshot(path: "checkout.dump.cbor", tier: :full)'
```

By the time the command returns, both the worker and the VM have exited.
The file `checkout.dump.cbor` still holds the history you asked the worker
to keep at the start of the request.

- **`ShadowRing` remembers calls.** The tail call to `loop/1` reuses a stack
  frame. Arming the ring keeps the first 16 entries and a rolling tail of 48
  frames by default, with repeat counts for recurring loops and a gap when
  entries roll off. On an abnormal exit, DREAM remembers the worker's
  registered name or initial module, function and arity in a bounded
  `RecentlyCrashedSet`. If a supervisor restarts a matching worker within
  **10 minutes**, the replacement automatically arms its ring. That gives
  you a trail on a repeat failure even if the first one caught you by surprise.
- **`StateLineage` remembers changes.** Its 16-entry ring associates a
  received message with before-and-after digests when the state changes at
  a loop boundary. The digests can show which message changed the state.
  Read the actual quantities from the exception, which includes both.
- **`CausalToken` follows a request.** The call to `dreamvm:context/1` or
  `DreamVM.context/1` tags this checkout with an ID and a route.
  The context travels through sends and spawns, so a downstream error can
  still point back to the request that started it.

## Find the checkout incident

Start with the summary, then open just the incident list. Use the incident
whose exit reason contains `short_reservation` and note its numeric
`incident_id`. Other processes on the node can have incidents of their own.

```sh
dreamvm inspect crashdump query --tier summary checkout.dump.cbor
dreamvm inspect crashdump query --tier section --section incidents checkout.dump.cbor
```

The exit reason `{short_reservation,1,2}` records the disagreement from the
worker's side. Set the shell variable `INCIDENT` to that row's ID so you can
follow the same worker through its retained events and state changes.

```sh
dreamvm debug rings checkout.dump.cbor --incident "$INCIDENT" --json
dreamvm debug lineage checkout.dump.cbor --incident "$INCIDENT" --json
```

Read the incident's recent senders alongside its stack and transitions.
The flight and shadow ring excerpts also show node-level evidence, so match
the pid before attributing an event to this worker. Check `truncations` if
you need to know where a ring or query stopped.

## Replay the exchange

Pass the incident ID after `export`, or omit it to use the latest incident
in the dump. Each `--pa` accepts a compiled `.beam` file or a directory
containing those files, such as an application's `ebin/`. Repeat `--pa` for
additional paths. DREAM can infer the entry function from the dump. Here
you know the zero-argument reproducer, so you can name it explicitly.

```sh
dreamvm debug export "$INCIDENT" --dump checkout.dump.cbor --pa "$BEAM" \
  --module "$MODULE" --function submit --out checkout.sim.cbor
dreamvm debug replay checkout.sim.cbor --pa "$BEAM" --interactive
```

Export runs the entry in simulation and minimizes a failing scenario. The
`.sim.cbor` file holds the seed and schedule for that run. Keep the matching
`.beam` code with it and check the failure reason against the original
incident. A snapshot alone can't supply a missing input or entry point.

At the replay prompt, try `inspect`, `step-back 1`, and `step 1` to see which
process has control on either side of a scheduler turn. Leave with `quit`.
To jump across processes to the sender, start replay with `--step-cause`.

```sh
dreamvm debug replay checkout.sim.cbor --pa "$BEAM" --step-cause --json
```

When the sampled receive has a unique matching send, the result names the
receiving turn, the sending turn, and the sender pid. You've moved from the
worker that reported the mismatch to the process that supplied its input.
If more than one send fits the evidence, the result reports `found: false`.

## Find the revision that introduced it

In the application's Git repository, choose a passing revision (`GOOD`) and
a failing revision (`BAD`) on a linear stretch of history. For this worker,
use revisions that both contain the checkout module with the same exported
entry. Run from the repository root with the exported scenario there. For
Erlang, point `--pa` at the directory containing the versioned source.

```sh
dreamvm debug bisect --scenario checkout.sim.cbor --good "$GOOD" --bad "$BAD" \
  --pa . --json
```

Bisect compiles each revision's Erlang source in a temporary worktree and
probes it with the fixed scenario. For Elixir, supply a probe that compiles
`checkout.ex` at each revision before replaying the scenario.

```sh
dreamvm debug bisect --scenario checkout.sim.cbor --good "$GOOD" --bad "$BAD" \
  --command 'dreamvm elixirc checkout.ex || exit 125
    dreamvm test --sim --replay "$DREAMVM_BISECT_SCENARIO" --pa Elixir.Checkout.beam' --json
```

If compilation fails, `|| exit 125` tells bisect to skip that revision.
DREAM sets `$DREAMVM_BISECT_SCENARIO` to the absolute path of the saved
scenario so each temporary worktree replays the same file.
A skipped revision can leave more than one possible culprit. In that
case the result distinguishes the first testable bad revision from a
proven first bad commit. Use the
[bisect reference](../../reference/cli/debug-and-inspect.md#bisect-a-regression)
if your project needs a custom build or a more specific failure check.

## Collect another clue on a running node

On a deployed service you can arm the worker by its registered name and tag
requests at an ingress function, without changing its source. For a service
named `checkout_worker` whose ingress is the Erlang module `checkout`, these
terminal commands **print the Erlang calls** you'll need on the node.

```sh
dreamvm debug arm-shadow checkout_worker
dreamvm debug lineage checkout_worker
dreamvm debug arm-context --match checkout:submit/0 --route checkout
```

Evaluate the printed calls in the target node's Erlang shell. For the
Elixir implementation, match the `Checkout` module in IEx.

```elixir
DreamVM.Debug.shadow_stack(:checkout_worker, head: 16, tail: 48)
DreamVM.Debug.arm_lineage(:checkout_worker, true)
DreamVM.Debug.arm_context({Checkout, :submit, 0}, %{route: "checkout", ttl_ms: 300_000})
```

The ingress rule tags matching calls for five minutes. Read the recorded
state transitions with `dreamvm_debug:lineage(checkout_worker).` in Erlang
or `DreamVM.Debug.lineage(:checkout_worker)` in IEx. To pause just that worker,
`dreamvm debug freeze checkout_worker --scope process --lease-ms 30000`
prints the call to evaluate. In Erlang, bind the lease ID with
`{ok, LeaseId, _} = dreamvm_debug:freeze(checkout_worker, process, 30000).`
and release it early with `dreamvm_debug:thaw(LeaseId).` In IEx, use
`{:ok, id, _} = DreamVM.Debug.freeze(:checkout_worker, :process, 30_000)`
and `DreamVM.Debug.thaw(id)`. Otherwise the lease expires.

## Inspect the case with an editor or an assistant

For source breakpoints, configure your editor's Debug Adapter Protocol
server to run `dreamvm debug dap --stdio --pa checkout.beam` for Erlang
or `dreamvm debug dap --stdio --pa Elixir.Checkout.beam` for Elixir.
Launch module `checkout` or `Elixir.Checkout`, respectively, and function
`submit` with an empty argument list. The editor runs
a fresh simulation from that call and can step backward through its own
execution. Use CLI replay when you need the schedule in `checkout.sim.cbor`.

For an AI-assisted review, configure the client to launch the Model Context
Protocol server with the original dump as its evidence.

```sh
dreamvm mcp --stdio --dump checkout.dump.cbor
```

Leave the session at its read-only default. Ask the assistant to find the
checkout incident by exit reason, read its recent senders, and cite the pid
and incident ID behind its conclusion. The snapshot summary fits in 4 KiB.
From there, request one section at a time and use the 2 KiB
`dreamvm://session/summary` card to see which sections the client has read.

To check the fix in this example, change the sender's confirmation to
`{confirm, 1}` in Erlang or `{:confirm, 1}` in Elixir. Recompile with
`dreamvm erlc +debug_info checkout.erl` or `dreamvm elixirc checkout.ex`,
then run the saved scenario as a regression test.

```sh
dreamvm test --sim --replay checkout.sim.cbor --pa "$BEAM" --json
```

Look for `"outcome":"resolved"`. The same entry now completes under the
recorded schedule, and you have a test you can run again the next time the
checkout code changes.
