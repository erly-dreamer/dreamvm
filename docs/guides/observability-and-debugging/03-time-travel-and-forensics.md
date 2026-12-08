# Time travel and forensics

A checkout worker reserved one item, then got a message asking it to confirm
two. Its supervisor can start a healthy replacement, but querying that new
pid won't tell you who sent the second quantity. You can keep the failed
worker's history, then replay the exchange away from the node.

If you already have a DREAM CBOR dump, start at
[Find the checkout incident](#find-the-checkout-incident). To make a small
incident of your own, save this as `checkout.erl` in an empty directory.
`submit/0` means the function takes no arguments, so both a live node and
the simulator can start the same request.

```erlang
-module(checkout).
-export([submit/0]).

submit() ->
    ok = dreamvm_debug:shadow_stack(self(), true),
    ok = dreamvm_debug:arm_lineage(self(), true),
    {ok, _} = dreamvm:context(<<"checkout">>),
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

The two sends (the `!` operator) come from one process. The worker changes
its state after the first message and fails on the second. A monitor lets
another process wait for that exit and take a snapshot while the VM is up.

```sh
dreamvm erlc +debug_info checkout.erl
dreamvm erl -noshell -pa . -eval "
  {Pid, Ref} = spawn_monitor(checkout, submit, []),
  receive {'DOWN', Ref, process, Pid, _} -> ok end,
  ok = dreamvm:snapshot(#{path => <<\"checkout.dump.cbor\">>, tier => full}),
  halt()."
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
- **`CausalToken` follows a request.** The call to `dreamvm:context/1` tags
  this checkout with an ID and a route. The context travels through sends
  and spawns, so a downstream error can still point back to its ingress.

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

Give the exporter the dump, the selected incident, and the compiled code that
can reproduce it. In this example you know the entry function. For an
application, supply its compiled modules with `--pa` and either let DREAM
infer the entry or name an exported zero-argument reproducer.

```sh
dreamvm debug export "$INCIDENT" --dump checkout.dump.cbor --pa checkout.beam \
  --module checkout --function submit --out checkout.sim.cbor
dreamvm debug replay checkout.sim.cbor --pa checkout.beam --interactive
```

Export runs the entry in simulation and minimizes a failing scenario. The
`.sim.cbor` file holds the seed and schedule for that run. Keep the matching
`.beam` code with it and check the failure reason against the original
incident. A snapshot alone can't supply a missing input or entry point.

At the replay prompt, try `inspect`, `step-back 1`, and `step 1` to see which
process has control on either side of a scheduler turn. Leave with `quit`.
To jump across processes to the sender, start replay with `--step-cause`.

```sh
dreamvm debug replay checkout.sim.cbor --pa checkout.beam --step-cause --json
```

When the sampled receive has a unique matching send, the result names the
receiving turn, the sending turn, and the sender pid. You've moved from the
worker that reported the mismatch to the process that supplied its input.
If more than one send fits the evidence, the result reports `found: false`.

## Find the revision that introduced it

In the application's Git repository, choose a passing revision (`GOOD`) and
a failing revision (`BAD`) on a linear stretch of history. For this worker,
use revisions that both contain `checkout.erl` with the same exported entry.
Run from the repository root with the exported scenario there and point
`--pa` at the directory containing the versioned source.

```sh
dreamvm debug bisect --scenario checkout.sim.cbor --good "$GOOD" --bad "$BAD" \
  --pa . --json
```

Bisect compiles that revision's Erlang source in a temporary worktree and
probes it with the fixed scenario. A skipped revision can leave more than
one possible culprit. In that case the result distinguishes the first
testable bad revision from a proven first bad commit. Use the
[bisect reference](../../reference/cli/debug-and-inspect.md#bisect-a-regression)
if your project needs a custom build or a more specific failure check.

## Collect another clue on a running node

On a deployed service you can arm the worker by its registered name and tag
requests at an ingress function, without changing its source. For a service
named `checkout_worker`, these terminal commands **print the Erlang calls**
you'll need on the node.

```sh
dreamvm debug arm-shadow checkout_worker
dreamvm debug lineage checkout_worker
dreamvm debug arm-context --match checkout:submit/0 --route checkout
```

Evaluate the printed `dreamvm_debug:shadow_stack/2`, `arm_lineage/2`, and
`arm_context/2` calls in the target node's Erlang shell. The ingress rule
tags matching calls for five minutes by default. To pause just that worker,
`dreamvm debug freeze checkout_worker --scope process --lease-ms 30000`
prints the call to evaluate. Its live result is `{ok, LeaseId, Pids}`.
Pass that numeric ID to `dreamvm debug thaw` and evaluate the printed
`dreamvm_debug:thaw/1` call to release it early. Otherwise the lease expires.

## Inspect the case with an editor or an assistant

For source breakpoints, have your editor start `dreamvm debug dap --stdio
--pa checkout.beam` as its Debug Adapter Protocol server. Launch module
`checkout`, function `submit`, with an empty argument list. The editor runs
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
`{confirm, 1}`. Recompile and run the saved scenario as a regression test.

```sh
dreamvm erlc +debug_info checkout.erl
dreamvm test --sim --replay checkout.sim.cbor --pa checkout.beam --json
```

Look for `"outcome":"resolved"`. The same entry now completes under the
recorded schedule, and you have a test you can run again the next time the
checkout code changes.
