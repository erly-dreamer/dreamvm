# Cold-handle custody instruction counts, 2026-11-21

[Cold handle lifetime](../../design/term/cold-handle-lifetime.md) adds per-process
custody, message and ETS carriers, and retirement for resources and magic
references. Before it, a slot lived until the VM stopped. This run counts the
executed user-mode instructions it adds. It makes no wall-time claim.

## Settings

- Baseline: the integration tip the custody branch merged. Candidate: that merge.
  Both are ordinary `cargo build --release -p dreamvm-cli` executables.
- Pinned OTP 29.0.5. Each command is `dreamvm escript <workload>`, pinned with
  `taskset -c 24-31`, and counted with `perf stat -e instructions:u`.
- Six interleaved pairs per phase, alternating the order (A/B, B/A, ...). Each
  leg reports its minimum. The A/A phase runs the baseline on both legs.
- The host was not quiet, so these counts carry no timing claim.
- Each workload prints a `work_digest`, and both products print the same one.

## Workloads

| Name | Work |
| --- | --- |
| `msg` | 200k round trips of `{Pid, N, [N, N + 1, {a, N}]}` between two processes, under `+S 1:1` |
| `gc` | 3,000 iterations that build a 2,000-element list and tuple, with a forced GC every 50 |
| `res` | 100k iterations, each allocating, using, and dropping one `atomics` and one `counters` array |

`msg` has a single scheduler because, with all schedulers, idle-scheduler
spinning moved the counts by 20 to 40 percent between runs.

## Result

| Workload | A/A delta | A/B delta | Baseline min |
| --- | ---: | ---: | ---: |
| `msg` | -0.01% | +0.36% | 9.291e9 |
| `gc` | -0.04% | +0.44% | 1.270e10 |
| `res` | +0.09% | +7.49% | 5.311e9 |

The repeated runs varied by 0.4 percent at most in every phase.

`res` adds about 400M instructions for 200k handles, about 2,000 per handle.
An instruction-sampled symbol diff splits it in two parts:

- About 620 instructions per handle free the slot, work the baseline never did:
  `retire`, the finalizer queue, `drain_finalizers`, `run_destructor`, and the
  final `Arc` drop.
- About 490 instructions per handle are per-process custody: `insert_clone`,
  `insert`, the entry drop at sweep, and `ColdCustody::drop`. The SipHash
  `RandomState` probes of the custody map are about 80 of those.

`msg` and `gc` pay for one header test in the slab walk and the larger
`DetachedTerm`. The `cold_refs` vector grows it from 56 to 80 bytes.

A follow-up keeps that list behind one pointer (`ColdCarriers`), which brings
`DetachedTerm` back to 64 bytes. On `msg` it measured -0.09% against the
inline vector, with an A/A control of -0.02%, and `res` did not change.

## Replay

```bash
cat > ab.sh <<'SH'
w=$1; reps=$2
run() { taskset -c 24-31 perf stat -x';' -e instructions:u -o /dev/stdout \
  ./dreamvm-$1 escript "$PWD/$w.escript" 2>/dev/null | awk -F';' '/instructions/{print $1}' | tail -1; }
for phase in AA AB; do for i in $(seq "$reps"); do
  x=baseline; [ "$phase" = AA ] && y=baseline || y=candidate
  if [ $((i % 2)) = 0 ]; then echo "$phase A $(run $x)"; echo "$phase B $(run $y)"
  else echo "$phase B $(run $y)"; echo "$phase A $(run $x)"; fi
done; done
SH
bash ab.sh res 6
```

The workloads, as `msg.escript`, `gc.escript`, and `res.escript`:

```erlang
#!/usr/bin/env escript
%%! -noshell +S 1:1
%% Message passing: 200k round trips of a small tuple/list term between two processes.
main(_) ->
    Self = self(),
    P = spawn(fun() -> echo(Self) end),
    N = 200000,
    Sum = ping(P, N, 0),
    P ! stop,
    io:format("work_digest=~p~n", [Sum]).
ping(_, 0, Acc) -> Acc;
ping(P, N, Acc) ->
    P ! {self(), N, [N, N + 1, {a, N}]},
    receive {pong, V} -> ping(P, N - 1, Acc + V) end.
echo(Parent) ->
    receive
        {From, N, [A, B, {a, _}]} -> From ! {pong, (N + A + B) rem 7}, echo(Parent);
        stop -> ok
    end.
```

```erlang
#!/usr/bin/env escript
%%! -noshell
%% GC-heavy: builds and drops short-lived lists, forcing many minor and full collections.
main(_) ->
    Sum = loop(3000, 0),
    io:format("work_digest=~p~n", [Sum]).
loop(0, Acc) -> Acc;
loop(N, Acc) ->
    L = lists:seq(1, 2000),
    T = list_to_tuple([{X, [X]} || X <- L]),
    case N rem 50 of 0 -> true = erlang:garbage_collect(); _ -> ok end,
    loop(N - 1, Acc + element(1, element(N rem 2000 + 1, T))).
```

```erlang
#!/usr/bin/env escript
%%! -noshell
%% Resource create/drop: 100k atomics and counters arrays allocated, used once, and dropped.
main(_) ->
    Sum = loop(100000, 0),
    true = erlang:garbage_collect(),
    io:format("work_digest=~p~n", [Sum]).
loop(0, Acc) -> Acc;
loop(N, Acc) ->
    A = atomics:new(1, []),
    ok = atomics:add(A, 1, N),
    C = counters:new(1, []),
    ok = counters:add(C, 1, 2),
    loop(N - 1, Acc + atomics:get(A, 1) + counters:get(C, 1)).
```
