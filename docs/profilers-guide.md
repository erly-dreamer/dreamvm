# Profilers migration guide

Which profilers work on DREAM, which are blocked, and what to use
instead while blocked ones are in flight.

**DREAM version:** v0.6 target (current main).

Status key used in this document:

- **Works** -- end-to-end verified on DREAM; use it as you would on C BEAM.
- **Partial** -- the substrate landed but the tooling layer is not yet wired;
  workarounds available.
- **Blocked** -- a required primitive is missing; do not attempt.

For general observability (logging, crash dumps, trace env vars), see
`docs/operator-observability.md`.

---

## Quick-reference table

| Profiler | Mix task | Status |
| -------- | -------- | ------ |
| `tprof` (OTP 26+) | `mix profile.tprof` | Partial |
| `cprof` | `mix profile.cprof` | Works |
| `fprof` | `mix profile.fprof` | Blocked |
| `eprof` | `mix profile.eprof` | Blocked |
| `:fprof.apply/3` | (direct API) | Blocked |
| `:eprof.start_profiling/1` | (direct API) | Blocked |
| `recon_trace:calls/2` | (community library) | Partial |

---

## cprof -- call-count profiler (Works)

`mix profile.cprof` counts function calls with near-zero overhead.
It uses `erlang:trace_pattern/3` with the `call_count` flag, which
landed as part of the Phase 8b substrate work (`trace_pattern/3
[call_count]` cprof substrate). The full `cprof` module auto-loads
from OTP and runs through the DREAM interpreter unchanged.

**Substrate:** `erlang:trace_pattern/3` with `[call_count]`.

**Use it:**

    mix profile.cprof --fun "MyModule.hot_path/2" -- arg1 arg2

Or directly:

    :cprof.start()
    result = MyModule.hot_path(arg1, arg2)
    :cprof.pause()
    :cprof.analyse(MyModule) |> IO.inspect()
    :cprof.stop()
    result

**Known divergence:** the per-MFA call-count accumulator resets when
DREAM reloads a module (hot reload path). On C BEAM, `cprof` survives
a `code:purge/1` + `code:load_binary/3` cycle and continues counting
from the previous value. DREAM resets the counter on the next
`trace_pattern/3` call after a reload. This only matters if you are
profiling across rolling reloads.

---

## tprof -- OTP 26+ combined profiler (Partial)

`tprof` (introduced in OTP 26) is the unified profiler that can
measure call counts, call time, and heap allocations in a single run.
It is a pure-Erlang module built on top of `erlang:trace_pattern/3`
and `erlang:trace/3`, both of which have landed in DREAM.

`mix profile.tprof` loads the `tprof` module from OTP, which
auto-loads and runs through interp.

**Substrate:**

- `erlang:trace_pattern/3` -- landed (Phase 8b).
- `erlang:trace/3` -- landed (earlier; backs `mix profile.tprof`).
- IP-tracer port (`erts_internal:trace_session_*` internal surface) --
  not yet wired; DREAM uses an in-process tracer sink, not an
  IP-tracer port.

**What works:** call-count mode (`type => call_count`). Example:

    result = :tprof.profile(fn -> MyModule.work() end,
                            pattern: {MyModule, :_, :_},
                            type: :call_count)
    :tprof.format(:tprof.analyze(result))

**What does not work yet:**

- `type => call_time` -- the `call_time` per-MFA accumulator is
  stubbed. The `tracer` side of `erlang:trace/3` (IP-tracer port
  wiring) is deferred (backlog: "IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate)").
- `type => heap` -- heap-allocation tracing is not implemented.
- `mix profile.tprof` with the default `call_time` type will fail
  with an undef or return empty results. Pass `type: :call_count`
  explicitly until the `call_time` substrate lands.

**Workaround for timing data:** use `cprof` for call counts plus
wall-clock measurement via `:timer.tc/1,2,3`:

    {usec, result} = :timer.tc(fn -> MyModule.work() end)

---

## fprof -- flame-graph time profiler (Blocked)

`mix profile.fprof` and the direct `:fprof.apply/3` API are
**blocked**. `fprof` requires a dedicated profiling tracer that
records timestamped call/return events to a trace file, then analyses
the file to produce call-graph and total-time reports.

**Substrate:** `erly-fprof` + `erly-fprof-tokio` are scoped and exist
in erly but not yet wired into DREAM. The consumer crate
(`dreamvm-bif-runtime-tools`) that would expose the BIF surface matching
OTP's `runtime_tools` application boundary is not yet created. Status:
ERLY-OWNED, scoped, awaiting consumer (see backlog *Erly consumption*
section, `erly-fprof-tokio`).

**What happens if you try:** `:fprof` auto-loads from OTP but calls
down into tracer setup that requires the IP-tracer port surface; the
tracer port open will fail with undef or `badarg`.

**Workaround:**

For aggregate hot-path identification, use `cprof`:

    :cprof.start()
    MyModule.work()
    :cprof.stop()
    :cprof.analyse() |> IO.inspect()

For wall-clock breakdown without a flame graph, use `:timer.tc/1`
around the sections you suspect:

    {usec, _} = :timer.tc(MyModule, :suspected_hot_fn, [arg])

**Timeline:** `fprof` will work once `dreamvm-bif-runtime-tools` wires
`erly-fprof-tokio`. Track the "erly-fprof-tokio + erly-eprof-tokio"
backlog entry.

---

## eprof -- call-count + time profiler (Blocked)

`mix profile.eprof` and `:eprof.start_profiling/1` are **blocked**
for the same reason as `fprof`: the `call_time` per-MFA accumulator
and IP-tracer port surface are not yet wired.

**Substrate:** `erly-eprof` + `erly-eprof-tokio` are ERLY-OWNED,
scoped, awaiting the same `dreamvm-bif-runtime-tools` consumer as
`fprof`. The per-MFA `call_time` accumulator is also explicitly listed
in the BIF surface gap-fill cluster (backlog: "IP-tracer port wiring;
`call_time` per-MFA accumulator (`:eprof` substrate)").

**What happens if you try:** `:eprof.start_profiling/1` sets up
tracing via `erlang:trace/3` with `call` + the `{tracer, Pid}` option.
DREAM's `erlang:trace/3` does not support process-tracer delivery yet
(only the in-process tracer sink is wired); the call will either return
an error or silently produce no data.

**Workaround:** same as `fprof` above -- use `cprof` for counts and
`:timer.tc/1` for timing.

**Timeline:** same `dreamvm-bif-runtime-tools` work item as `fprof`.
The two unblock together.

---

## recon_trace:calls/2 -- community tracing library (Partial)

`recon_trace` (the `recon` hex.pm package) traces function calls in
production using `erlang:trace/3` with a rate-limiter. It is a popular
alternative to `dbg` for production diagnosis. `redbug` is a similar
community front-end with a slightly different API.

**Packages:**

- `recon`: https://hex.pm/packages/recon
- `redbug`: https://hex.pm/packages/redbug

Neither is OTP-bundled; both require a rebar3 or mix project to fetch.

**Substrate:** `erlang:trace/3` has landed. `recon` itself is a pure-
Erlang library that auto-loads from fetched `.beam` files.

**What works:** `recon_trace:calls/2` completes without error. The
rate-limiter setup, the argument parsing, and the `erlang:trace_pattern/3`
call all succeed. Basic usage (once the delivery gap is resolved):

    :recon_trace.calls({MyModule, :my_fun, :_}, 100)

**What does not work yet:**

- The `{tracer, Pid}` delivery path in `erlang:trace/3` is not wired.
  `recon_trace` spawns a receiver process and passes it as the tracer;
  DREAM's trace infrastructure uses an in-process sink rather than
  per-process tracer delivery. Trace messages will not arrive at the
  `recon_trace` receiver, so the printout will be empty.
- `recon_trace:calls/3` with a custom formatter has the same problem.
- `redbug:start/2` has the same gap for the same reason.

**CI probe:** `crates/dreamvm/tests/recon_probe.rs` -- permanently
`#[ignore]`d because fetching `recon` from hex.pm requires rebar3 +
network access, neither of which is available in the standard `cargo
test` environment. Run manually:

    bash scripts/recon_probe.sh

The script fetches `recon 2.5.6`, compiles it in a scratch rebar3
project, and runs a probe module that calls `recon_trace:calls/2`.
Currently it confirms the setup half succeeds and prints a "no output =
delivery not wired" notice. When process-tracer delivery lands,
re-run the script and verify at least one trace line is printed, then
drop the `#[ignore]` from the test and wire the Scheduler harness.

**Workaround:** use DREAM's substrate trace variables for production
call tracing:

    DREAMVM_TRACE_DISPATCH=1 dreamvm-cli daemon ...

Pipe through `grep MyModule` to filter. Volume is high on a busy node;
use in short bursts.

The `:dbg` module (pure Erlang on top of `erlang:trace/3`) has the same
status as `recon_trace` for the same reason. Use `DREAMVM_TRACE_DISPATCH`
until process-tracer delivery is wired.

**Timeline:** process-tracer delivery in `erlang:trace/3` is the unlock
for `recon_trace`, `redbug`, and `:dbg`. It is in the observability
backlog alongside the IP-tracer port work.

---

## Summary: recommended setup for DREAM today

For **call-count hot-path identification**, `cprof` works end-to-end.
It is the go-to profiler for DREAM at v0.6.

For **timing data**, wrap suspects with `:timer.tc/1,2,3`. Combine with
`cprof` output to rank candidates before reaching for a flame graph.

For **call-count plus limited OTP 26+ features**, `tprof` with
`type: :call_count` works. Avoid the default `type: :call_time` until
the `call_time` substrate lands.

For **production call tracing** (rate-limited, zero profiler overhead),
use `DREAMVM_TRACE_DISPATCH` with a `grep` filter until `recon_trace`
process-tracer delivery is wired.

`fprof` and `eprof` (flame graphs, per-function time breakdown) are the
highest-value missing profiler surface. They unblock together when
`dreamvm-bif-runtime-tools` wires `erly-fprof-tokio` and
`erly-eprof-tokio`. Track that backlog entry.
