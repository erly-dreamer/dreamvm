# Dev-tool usability floor -- re-measured 2026-06-15

Re-measurement of the CB-4u "usability floor" (boot completes in
tolerable time + memory, no OOM / hang / crash) on current main
(`44240218`, flip-ON default = `["unsafe-arena"]` on `dreamvm` +
`dreamvm-cli`). The backlog numbers were last-known and stale; this run
gets the real current state after the session's dispatch + copy + GC +
boot fixes.

This is the **usability floor**, NOT the Gate-2 ratio. The question is
"is the tool usable" (completes, tolerable time + memory, no OOM/hang),
not "is it within 1.5x of C BEAM". The ratio is the separate deferred
concern.

## Method

- Binary: `cargo build --release -p dreamvm-cli` -> `dreamvm-cli`
  (multi-call dispatcher; `dreamvm-cli <tool> ...`). rebar3 is itself an
  escript, run via `dreamvm-cli escript <rebar3> ...`.
- Reference: the `mise.toml`-pinned OTP 29.0.1 / Elixir
  1.20.0-rc.6-otp-29 / rebar3 3.25.1.
- Measurement: a `wait4`-based harness (`/tmp/measure.py`); `ru_maxrss`
  is the same metric GNU `/usr/bin/time -v` reports as "Maximum resident
  set size" (GNU `time` is not installed on this host). Wall-clock is
  monotonic; each run is capped with a timeout so a hang is recorded.
- Key tools run 2-3x; the box is shared, so treat absolutes as
  ballpark. RSS was rock-steady across runs (variance < 1%).

## Per-tool results

Wall + RSS are the median of 2-3 runs. "Ratio" = DREAM / C-BEAM wall
(lower is better). The verdict is the usability call, not the ratio.

| Tool | DREAM wall | DREAM RSS | DREAM exit | C BEAM wall | C BEAM RSS | wall ratio | Verdict |
|------|-----------|-----------|------------|-------------|-----------|-----------|---------|
| `erl` boot (`-eval 'erlang:display(ok),halt().'`) | 0.49s | 189 MB | 0 | 0.10s | 73 MB | ~4.9x | USABLE |
| `erlc` (small `.erl`) | 0.72s | 468 MB | 0 | 0.14s | 44 MB | ~5.1x | USABLE (`.beam` byte-identical) |
| `escript` (trivial source) | 0.70s | 460 MB | 0 | 0.16s | 86 MB | ~4.4x | USABLE (stdout matches) |
| `rebar3 version` | 0.80s | 427 MB | 0 | 0.18s | 84 MB | ~4.4x | USABLE (was ~12s -- ~15x faster) |
| `rebar3 new lib mylib` | 1.82s | 437 MB | 0 | -- | -- | -- | USABLE (all 6 files written) |
| `rebar3 compile` | 0.84s | 443 MB | 1 | 0.24s | 95 MB | -- | BROKEN (GAP-R2 `{badfun}`) |
| `elixir -e 'IO.puts(:ok)'` | 0.72s | 436 MB | 0 | 0.15s | 85 MB | ~4.7x | USABLE (NO OOM) |
| `iex` (boot to prompt + exit) | TIMEOUT | 366 MB | TIMEOUT | 0.18s | 89 MB | -- | BROKEN (hangs, not OOM) |
| `mix --version` | 0.68s | 415 MB | 1 | 0.20s | 95 MB | -- | BROKEN (ParallelChecker gap) |
| `dialyzer --version` | 0.65s | 372 MB | 0 | 0.10s | 73 MB | ~6.4x | USABLE |

(Full PLT build skipped -- known-glacial per-instruction cliff; the
dialyzer *launcher* boots fine. The glacial number is a ratio concern,
not a usability-floor question for `--version`.)

## Headline answers

### Is the Elixir OOM real? NO -- it is STALE.

`elixir -e 'IO.puts(:ok)'` completes in **~0.72s at ~436 MB peak RSS,
exit 0, prints `ok`.** No OOM, no blowup, no hang. The host has ~124 GB
and Elixir never climbs above ~440 MB. The backlog's "Elixir boot
OOM-aborts under a 3 GB cap" was a stale `ulimit`/cgroup cap from an
earlier measurement context, NOT a current memory bug. The Elixir boot
path is now a clean, fast usability pass. **Drop the OOM alarm.**

(There is no memory-leak / non-reclamation signal anywhere in this
sweep -- DREAM's footprint is a flat ~190-470 MB per tool, ~2.6-5x C
BEAM's, steady across repeats. That is a static footprint cost, not a
leak. It is comfortably inside the usability floor.)

### What is `rebar3 version` now? ~0.80s (was ~12s).

The session's dispatch/loader work moved it from the last-known ~12s to
**~0.80s -- roughly a 15x improvement.** Output byte-identical to C
BEAM (`rebar 3.25.1 on Erlang/OTP 29 Erts 17.0.1`). This is now a
non-issue for the usability floor.

### Where does `rebar3 compile` stop? GAP-R2, unchanged.

Fails fast (~0.84s, exit 1) right after "Analyzing applications...",
before "Compiling": `{badfun,"<appdir>"}` raised at
`rebar_core:do/2` (rebar_core.erl:168). The app dir *string* is being
applied as a fun -- the `rebar_parallel:pool(fun erlang:apply/2, ...)`
worker-pool shape in `rebar_compiler_dag:populate_sources/5`. This
exactly matches the existing GAP-R2 backlog entry (re-confirmed on
current main). `rebar3 new` works; `compile` is the wall.

Observed stack (DIAGNOSTIC=1):

```
{badfun,"/tmp/devtool-bench/r3test/mylib"}
[{rebar_core,do,2,[{file,"rebar_core.erl"},{line,168}]},
 {rebar3,run_aux,2,...},
 {rebar3,main,1,...},
 {escript,run,2,...},
 {escript,start,1,...},
 {dreamvm_boot_driver,handle_apply,3,...},
 {dreamvm_boot_driver,eval_script,1,...}]
```

## New bugs surfaced this sweep (file as backlog notes, not fixed here)

These are usability-floor blockers / divergences found while measuring.
This is a measurement lane -- docs only -- so they are recorded, not
fixed.

1. **`iex` HANGS (BROKEN).** `iex`, `iex --version`, `iex -e
   ':init.stop()'`, and `iex` with EOF on stdin all hit the timeout
   (60-120s) at a steady ~366 MB. It boots (RSS settles) but never
   reaches a responsive prompt and never terminates -- it is a HANG,
   not an OOM. C BEAM `iex` exits on EOF in ~0.18s. This is a
   usability-floor blocker for the interactive Elixir shell, distinct
   from the `dream erl` REPL (which works). Likely the same shell/group
   driver gap that `dream erl` had to solve, not yet wired for the IEx
   `:elixir`/`IEx.Server` boot path.

2. **`mix` and `elixir <script>.exs` BROKEN: `Module.ParallelChecker.verify/1
   is undefined`.** `mix --version` and `elixir hello.exs` both fail
   (exit 1, ~0.7s, ~415 MB) at `Module.ParallelChecker.verify/1 is
   undefined or private`. The inline `elixir -e <code>` path works
   (it bypasses the parallel checker), but any path that compiles a
   module through Elixir's `ParallelChecker` -- mix, `.exs` scripts --
   trips this. This is the Elixir compiler-path gap that gates the whole
   `mix` toolchain. NB: `elixir -e 'IO.puts(:ok)'` (atom arg) works;
   the **`-e` string-literal quoting bug** (below) is a separate issue
   that ALSO breaks `IO.puts("ok")`.

3. **`erl -eval` / `elixir -e` argument string-mangling (BROKEN for
   string literals).** `dream erl -noshell -eval 'io:format("ok~n"),
   halt().'` fails with an `erl_scan` `{illegal,string}` error: the
   `-eval` payload is mangled before it reaches `erl_eval` -- the
   scanner stops right after `io:format("ok~n"` and the residual
   `"), halt().\n"` is rejected. `io:format("done\n")` fails with
   `syntax error before: '\\'` (backslash double-escaped). The same
   class hits `elixir -e 'IO.puts("ok")'` (the `"ok"` string literal is
   stripped -> `undefined variable "ok"`). The bare/atom forms
   (`halt(0).`, `erlang:display(ok),halt().`, `IO.puts(:ok)`) work, so
   the boot path is fine -- the bug is in how `dreamvm_boot_driver`
   forwards/escapes the `-eval` / `-e` string argument. This is a real
   BEAM-compat divergence in the command-line `-eval`/`-e` plumbing.
   (The measured `erl` boot number above uses a working eval form so the
   boot cost is real; the `-eval` string bug is independent of boot.)

## Bottom line

The Erlang-side dev tools are **usable** on current main: `erl`,
`erlc`, `escript`, `rebar3 version`, `rebar3 new`, `dialyzer --version`
all complete fast (sub-2s) with no OOM and no hang, and produce
correct output (the `erlc` `.beam` is byte-identical to C BEAM). DREAM's
per-tool footprint is a flat ~190-470 MB (~2.6-5x C BEAM, ~4.4-6.4x
slower wall) -- a static cost, well inside the usability floor, NOT a
leak. **The headline alarm (Elixir OOM) is stale and should be dropped.**

The genuine usability-floor blockers that remain are functional gaps,
not memory/perf:
- `rebar3 compile` -> GAP-R2 `{badfun}` (the Erlang build wall).
- `iex` hangs (interactive Elixir shell never reaches/exits prompt).
- `mix` + `.exs` compilation -> `ParallelChecker.verify/1 undefined`
  (the Elixir build-tool wall).
- `-eval` / `-e` string-literal argument mangling (cmdline plumbing).

None of these is an OOM or an irreducible perf cliff; they are
correctness gaps in the interp/boot-driver/Elixir-compiler paths.
