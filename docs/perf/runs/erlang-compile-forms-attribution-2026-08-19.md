# `compile:forms/2` on an embedded OTP profile against pinned OTP 29.0.5

## Outcome

Compiling one small Erlang module inside DREAM is not a compile-path problem, an
embedded-bytes problem, or a first-load problem. Of the three candidates named
when the 46-second figure was first recorded, two are measurably not it. The
third is, and most of what the test was actually waiting on turns out to be the
collector arm its own binary happens to be built with.

`crates/dreamvm-host-runtime/tests/embedded_application_boot.rs` measured 45.4s
and 47.6s for its two `compile_and_load_blocking` calls over a 58-line Erlang
module. The same compile in the shipped release build takes **293 ms**. The gap
decomposes as:

| candidate | verdict | evidence |
| --- | --- | --- |
| the embedded-bytes code path | **no** | ZIP inflate is 1.33% of the profile; the archive is worth 2.97x on instructions once, at first-load |
| first-load of the compiler modules | **no** | in the failing test's own configuration a cold VM's first compile of a *three-line* module -- which pays all of first-load -- takes 1.375s of the 45.4s |
| the interpreter | **yes** | 65.6x OTP's instructions per compile in the shipped build; 2 330x in the safe collector arm the test binary is built with |

Nothing about this is specific to `compile:forms/2`. 65.6x is where the
[interpreted library code run](interpreted-library-code-2026-08-10.md) puts the
shapes a compiler is made of (`io_lib:format` 65x, `persistent_term:get` 33x,
`ets:lookup` 19x, `lists:reverse` 16x). A compile is that code and almost
nothing else, so it lands exactly where those rows predict. There is no local
optimisation to take here, and none is proposed.

## Method

One Erlang module, `cperf2`, compiled once by the pinned `erlc` and run
identically on both engines through `-pa`. It times the four stages the host
runtime's `Node::compile_and_load` uses -- `erl_scan:string/1`,
`erl_parse:parse_form/1` per form, `compile:forms/2`, then `code:load_binary/3`
-- and repeats them N times in one VM. The subject is the exact 58-line
`SHUTDOWN_ORDER_PROBE` from the failing test; a three-line module is the control.

Each iteration renames the module, which matters: an earlier version of the
probe reloaded one module name N times, and the accumulating purge cost moved
OTP's marginal cycles by 74% between the N=1..4 and N=4..12 windows. With
distinct names both engines are flat to within 0.4% across those windows.

Running the same source N times in one VM is what separates the two costs. The
first iteration pays first-load of the compiler chain plus one compile; every
later iteration pays only the compile. With boot measured separately at N=0:

    marginal   = (N=12 - N=4) / 8
    first-load = (N=1 - N=0) - marginal

`perf stat -r 5 -e task-clock:u,cycles:u,instructions:u`, DREAM at its default
config and OTP pinned `+S 1:1 +sbwt none` per the cross-VM comparability rules.
The host carried other lanes throughout, which is why the verdict rides on
`instructions:u` and the wall figures are labelled as colour.

## Counters

DREAM release default build (`unsafe-arena`, `unsafe-jit`, jemalloc, embedded
OTP) against OTP 29.0.5, 58-line module:

| component | metric | OTP | DREAM | ratio |
| --- | --- | ---: | ---: | ---: |
| VM boot | instructions | 730.1 M | 1 148.8 M | 1.57 |
| VM boot | cycles | 439.1 M | 627.5 M | 1.43 |
| compiler-chain first-load | instructions | 616.4 M | 1 832.4 M | **2.97** |
| compiler-chain first-load | cycles | 317.3 M | 1 212.7 M | 3.82 |
| marginal compile | instructions | 41.7 M | 2 738.4 M | **65.64** |
| marginal compile | cycles | 25.8 M | 1 181.3 M | 45.77 |
| marginal compile | task-clock | 7.1 ms | 293.1 ms | 41.16 |

The marginal row reproduces across windows: 65.46x on iterations 2-4 and 65.64x
on iterations 5-12, so there is no warm-up term hiding in it.

Cycles rise more slowly than instructions, so DREAM retires this work at 2.32
instructions per cycle against OTP's 1.62. That is the usual shape in this
workspace -- DREAM does more work per operation, at better IPC than C BEAM's
threaded dispatch achieves -- and it is why the wall ratio (41x) is well below
the instruction ratio (66x).

First-load is 40% of DREAM's first compile and 94% of OTP's. OTP's compile is so
cheap that loading the compiler dominates it; DREAM's is not.

## The embedded-bytes path is not implicated

The embedded profile reads every module out of a Deflated ZIP held in memory,
where the OTP control reads `.beam` files off the filesystem. That difference is
worth 2.97x on instructions, once, at first-load. The archive's central directory
is parsed once and cached and entries are located by `by_name` rather than by
scan (`crates/dreamvm-code-server/src/embedded.rs`), so there is no per-lookup
re-parse to find, and the profile below puts all zlib work at 1.33%.

The decisive control is in the failing test's own configuration: a cold VM whose
**first** compile is the three-line module -- so it pays the entire
compiler-chain first-load and almost no compile -- finishes in **1.375s**.
Against 45.4s for the 58-line module in the same arm, first-load is 3% of what
the test was waiting for. The other 97% is the compile.

The same control settles the comparison that prompted the question. The Elixir
probe in that file compiles three lines inside 10s, the Erlang one needs 45s for
58 lines, and the difference is not the language or the code path: on OTP itself
a three-line module costs 135 ms first and 1 ms after, against 155 ms and 8 ms
for the 58-line one. Almost all of a first compile is fixed cost on either
engine, so a three-line probe was never evidence about a 58-line one.

## Where the cycles are

`perf record -F 499`, six compiles of the 58-line module, release default build,
2 176 samples, grouped by symbol owner. This one was taken with the earlier
same-module-name probe, before the rename; nothing in the top thirty symbols is
purge or reload work, so the grouping stands:

| group | share |
| --- | ---: |
| Cranelift + regalloc2 (JIT compilation) | 28.6% |
| interpreter dispatch (`dreamvm_interp`) | 24.7% |
| term machinery (`dreamvm_term`) | 21.4% |
| allocator (jemalloc) | 1.9% |
| zlib (the embedded archive) | 1.3% |
| GC (`dreamvm_gc`) | 0.4% |

The heaviest single symbols are `Dispatcher::run` 7.1%, `tagged::view` 6.5%,
`compare_terms_iterative` 5.1%, `dispatch_instr` 4.0% and `tagged::drop_word`
3.6%. Term comparison being the third-hottest thing is the compiler's own shape
showing through: its passes are built on ordered sets and maps over abstract
forms.

## Build arms

Marginal instructions and task-clock per compile, all release builds of the
`dreamvm` CLI on the same embedded OTP profile, so only the feature set differs.
The first two rows are the `-r 5` run above; the two feature-stripped builds were
sampled at `-r 2`, which is enough for differences of this size and not enough to
read a few percent off.

| build | instructions | vs OTP | task-clock | vs OTP |
| --- | ---: | ---: | ---: | ---: |
| OTP 29.0.5 | 41.7 M | 1x | 7.1 ms | 1x |
| `unsafe-arena` + `unsafe-jit` + jemalloc (shipped) | 2 738.4 M | 65.6x | 293.1 ms | 41x |
| `unsafe-arena`, no JIT | 1 735.1 M | 41.6x | 311.2 ms | 44x |
| no `unsafe-arena`, no JIT | 97 224.6 M | 2 330.5x | 9 367.1 ms | 1 316x |

Two things fall out of that table.

**The collector arm is the whole story of the test's 45 seconds.** Between the
third and fourth rows -- identical but for `unsafe-arena` -- instructions rise
56x and task-clock 30x. `dreamvm-host-runtime`'s default feature set is
`["beam"]`, so its test binaries run the safe snapshot arm while the shipped
`dreamvm` runs the arena, and on the safe arm `Term::clone` deep-copies where an
arena clone shares. A compiler passes large nested terms between passes
constantly, so this is close to the worst workload that difference has. 9.37s per
compile in a release safe-arm build, times roughly five for `opt-level = 0`, is
the 45.4s the test measured.

**The JIT is a net instruction loss on this workload.** Between the second and
third rows it costs 58% more instructions and returns 6% of wall (the shipped row
also carries jemalloc, so this is a feature-set A/B rather than a clean JIT one).
That is the big-code, low-reuse case: a compile touches a great many compiler
functions a handful of times each, so Cranelift's 28.6% of the profile is largely
compiling code that will not be re-entered enough to repay it. It is consistent
with what [the JIT admission-policy experiment](../experiments/jit-admission-policy.md)
already tracks, and this probe is a cheap, sharp workload to test any admission
change against.

Wall-clock, three iterations of the 58-line module, milliseconds, as colour only:

| engine and build | 1st | 2nd | 3rd |
| --- | ---: | ---: | ---: |
| OTP 29.0.5 | 155 | 8 | 11 |
| DREAM release, default features | 830 | 516 | 530 |
| DREAM release, safe arm | 7 971 | 7 643 | 7 225 |
| DREAM debug, default features | 14 503 | 7 526 | 7 616 |
| DREAM debug, safe arm -- the test binary's build | 45 400 | 47 600 | — |

The last row is the earlier idle-host instrumentation of the test itself; the
rows above it were taken under parallel load and are ordered correctly but not
individually precise.

## Verdict

No local optimisation was found and none is proposed. `compile:forms/2` behaves
exactly as DREAM's measured interpreted-library-code ratio predicts, so the lever
is interpreter throughput on ordinary Erlang, already carried as open work in
[status.md](../status.md).

This row is a better handle on that gap than the existing Mix probe. The
historical Mix measurement is an 18.90x whole-flow ratio whose honest boundary is
a fresh-VM app rebuild -- it includes starting Elixir and Mix, loading compiler
modules, and discovering manifests. This one compiles a single module in a warm
VM with boot and first-load subtracted, so it is a clean per-compile number, and
it reproduces in about a second per sample.

Two things worth carrying forward:

- A safe-arm measurement of anything term-heavy is not within a factor of two of
  the shipped arm; it is within a factor of fifty. Any timing budget written
  against a crate whose tests run the safe arm has to be sized in that arm, and
  no ratio between the two arms should be assumed from a different workload.
- The JIT admission question now has a compact adversarial workload.

## The probe

Compiled once with the pinned `erlc` and run on both engines with `-pa`, so the
two VMs execute identical bytecode. `run(["12", "probe58.erl"])` compiles the
named source twelve times; `probe58.erl` is `SHUTDOWN_ORDER_PROBE` lifted
verbatim out of the test, and `/dev/null` selects the built-in three-line
control.

```erlang
-module(cperf2).
-export([run/1]).

%% Compile the same source N times, each under a DISTINCT module name, so the
%% repeated-load purge cost of reloading one module name does not accumulate
%% into the marginal figure on either engine.
run(Args) ->
    [IterS, Path | _] = Args ++ ["/dev/null"],
    Iters = list_to_integer(IterS),
    Src = read_src(Path),
    lists:foreach(fun(N) -> one(N, Src) end, lists:seq(1, Iters)),
    ok.

read_src("/dev/null") ->
    "-module(cperf_probe).\n-export([answer/0]).\nanswer() -> 42.\n";
read_src(Path) ->
    {ok, Bin} = file:read_file(Path),
    binary_to_list(Bin).

rename(Src, N) ->
    Orig = hd(string:split(hd(tl(string:split(Src, "-module(", all))), ")")),
    New = Orig ++ "_" ++ integer_to_list(N),
    lists:flatten(string:replace(Src, Orig, New, all)).

now_ms() -> erlang:monotonic_time(millisecond).

one(N, Src0) ->
    Src = rename(Src0, N),
    T0 = now_ms(),
    {ok, Toks, _} = erl_scan:string(Src),
    T1 = now_ms(),
    Forms = parse(split(Toks, [], [])),
    T2 = now_ms(),
    {ok, Mod, Bin} = compile:forms(Forms, [binary, return_errors]),
    T3 = now_ms(),
    {module, Mod} = code:load_binary(Mod, "nofile", Bin),
    T4 = now_ms(),
    io:format("iter ~p mod ~p scan ~p parse ~p compile_forms ~p load ~p total ~p~n",
              [N, Mod, T1 - T0, T2 - T1, T3 - T2, T4 - T3, T4 - T0]).

split([], [], Acc) -> lists:reverse(Acc);
split([], Cur, Acc) -> lists:reverse([lists:reverse(Cur) | Acc]);
split([{dot, _} = D | Rest], Cur, Acc) ->
    split(Rest, [], [lists:reverse([D | Cur]) | Acc]);
split([T | Rest], Cur, Acc) -> split(Rest, [T | Cur], Acc).

parse(FormToks) ->
    [begin {ok, F} = erl_parse:parse_form(Ts), F end || Ts <- FormToks].
```
