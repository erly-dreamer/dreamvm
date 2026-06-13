# observer_cli investigation

<!-- STATUS: RESOLVED (B1-B4) -->
<!-- All four concrete blockers were fixed:
     B1 (io:rows/0 undef): CLOSED by the io_server Phase work; or see
        acceptance tests "observer_cli BIF-surface acceptance tests (B1-B4)".
     B2 (system_info tuple-key dispatch + missing atom keys): CLOSED by
        commit "bif(erlang): system_info tuple-key dispatch + observer_cli
        atom keys (B3+B4)".
     B3 (ets:info/2 NoSuchTable -> undefined): CLOSED in the same batch.
     B4 (recon --pa path): operational via --pa flag; no blocker.
     Acceptance tests committed in dreamvm-sched/tests/observer_cli_bif_surface.rs,
     all 5 tests green on just preflight.
     Blocker 5 (scheduler_wall_time always undefined) remains; it is a
     known non-crash gap documented in the backlog. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (B1-B4)**

All four crash blockers are confirmed fixed. The five-test suite in
`crates/dreamvm-sched/tests/observer_cli_bif_surface.rs` is on the
regular gate. The `scheduler_wall_time` gap (always `undefined`) is a
known non-crash gap tracked in the backlog. The full observer_cli TUI
has not been smoke-tested end-to-end, but all BIF surface gaps that
caused crashes are closed.

---

**Date:** 2026-06-06
**Branch:** worktree-agent-a8464a3d0b754b0b4

## What observer_cli is

`observer_cli` (github.com/zhongwencool/observer_cli) is a headless OPS
dashboard for BEAM nodes. Operators use it to inspect live process state,
ETS tables, memory allocators, and scheduler utilisation. Its core
dependency is `recon` (ferd/recon) for process introspection. Source is
present at `~/github/zhongwencool/observer_cli`.

## Probe code

The probe compiles a standalone Erlang module against Erlang 26 (available
at `~/.local/share/mise/installs/erlang/26.2.5.21/`) and runs it under
DREAM to surface the BIF surface gaps.

Compile observer_cli and recon, then compile the probe:

```bash
ERLC=~/.local/share/mise/installs/erlang/26.2.5.21/bin/erlc
$ERLC -I ~/github/zhongwencool/observer_cli/include \
      -o /tmp/observer_cli_beam \
      ~/github/zhongwencool/observer_cli/src/*.erl
$ERLC -o /tmp/recon_beam ~/github/ferd/recon/src/*.erl
```

Probe source (save as `/tmp/observer_cli_probe.erl`, then `erlc`):

```erlang
-module(observer_cli_probe).
-export([run/0]).

run() ->
    io:format("=== observer_cli probe under DREAM ===~n"),

    io:format("~n-- system_info probes --~n"),
    probe("otp_release",       fun() -> erlang:system_info(otp_release) end),
    probe("process_limit",     fun() -> erlang:system_info(process_limit) end),
    probe("port_limit",        fun() -> erlang:system_info(port_limit) end),
    probe("ets_limit",         fun() -> erlang:system_info(ets_limit) end),
    probe("port_parallelism",  fun() -> erlang:system_info(port_parallelism) end),
    probe("atom_limit",        fun() -> erlang:system_info(atom_limit) end),
    probe("atom_count",        fun() -> erlang:system_info(atom_count) end),
    probe("process_count",     fun() -> erlang:system_info(process_count) end),
    probe("port_count",        fun() -> erlang:system_info(port_count) end),
    probe("schedulers",        fun() -> erlang:system_info(schedulers) end),
    probe("multi_scheduling",  fun() -> erlang:system_info(multi_scheduling) end),
    probe("smp_support",       fun() -> erlang:system_info(smp_support) end),
    probe("kernel_poll",       fun() -> erlang:system_info(kernel_poll) end),
    probe("threads",           fun() -> erlang:system_info(threads) end),
    probe("thread_pool_size",  fun() -> erlang:system_info(thread_pool_size) end),
    probe("{wordsize,internal}",fun() -> erlang:system_info({wordsize, internal}) end),
    probe("{wordsize,external}",fun() -> erlang:system_info({wordsize, external}) end),
    probe("system_architecture",fun() -> erlang:system_info(system_architecture) end),
    probe("alloc_util_allocators",fun() -> erlang:system_info(alloc_util_allocators) end),

    io:format("~n-- statistics probes --~n"),
    probe("total_active_tasks",  fun() -> erlang:statistics(total_active_tasks) end),
    probe("context_switches",    fun() -> erlang:statistics(context_switches) end),
    probe("reductions",          fun() -> erlang:statistics(reductions) end),
    probe("io",                  fun() -> erlang:statistics(io) end),
    probe("garbage_collection",  fun() -> erlang:statistics(garbage_collection) end),
    probe("run_queue",           fun() -> erlang:statistics(run_queue) end),
    probe("scheduler_wall_time", fun() -> erlang:statistics(scheduler_wall_time) end),
    probe("wall_clock",          fun() -> erlang:statistics(wall_clock) end),

    io:format("~n-- io probes --~n"),
    probe("io:rows()", fun() -> io:rows() end),

    io:format("~n-- ets probes --~n"),
    probe("ets:all()", fun() -> erlang:length(ets:all()) end),
    probe("ets:info(schema,owner)", fun() -> ets:info(schema, owner) end),

    io:format("~n-- process_info probes --~n"),
    Self = self(),
    probe("process_info [group_leader,memory,reductions,message_queue_len]", fun() ->
        process_info(Self, [group_leader, memory, reductions, message_queue_len])
    end),

    io:format("~n-- erlang:processes() --~n"),
    probe("processes()", fun() -> erlang:length(erlang:processes()) end),

    erlang:halt(0).

probe(Name, Fun) ->
    try
        Val = Fun(),
        io:format("  OK   ~s => ~p~n", [Name, Val])
    catch
        C:E -> io:format("  FAIL ~s => ~w:~w~n", [Name, C, E])
    end.
```

Run under DREAM:

```bash
dreamvm-cli run /tmp/observer_cli_probe.beam observer_cli_probe:run/0
```

## DREAM probe output (B1-B4 fixed, re-probed 2026-06-06)

All probes green after B1-B4 fixes. Probe was expanded to cover more
keys; representative output below:

```
=== observer_cli probe under DREAM ===

-- system_info probes --
  OK  otp_release => "28"
  OK  process_limit => 262144
  OK  port_limit => 65536
  OK  ets_limit => 2053
  OK  port_parallelism => false
  OK  atom_limit => 1048576
  OK  atom_count => 140
  OK  process_count => 2
  OK  port_count => 0
  OK  schedulers => 1
  OK  multi_scheduling => disabled
  OK  smp_support => false
  OK  kernel_poll => false
  OK  threads => true
  OK  thread_pool_size => 0
  OK  {wordsize,internal} => 8
  OK  {wordsize,external} => 8
  OK  system_architecture => "x86_64-unknown-linux-gnu"
  OK  alloc_util_allocators => []

-- statistics probes --
  OK  total_active_tasks => 2
  OK  context_switches => {2,0}
  OK  reductions => {211,0}
  OK  io => {{input,0},{output,0}}
  OK  garbage_collection => {0,0,0}
  OK  run_queue => 2
  OK  scheduler_wall_time => undefined
  OK  wall_clock => {0,0}

-- io probes --
  OK  io:rows() => {error,enotsup}

-- ets probes --
  OK  ets:all() => 1
  OK  ets:info(schema, owner) => undefined

-- process_info probes --
  OK  process_info [group_leader,memory,reductions,message_queue_len] => [...]

-- erlang:processes() --
  OK  processes() => 2

=== probe complete ===
```

Acceptance tests committed in
`crates/dreamvm-sched/tests/observer_cli_bif_surface.rs` (5 tests,
all green, `just preflight` clean).

## First failure

`io:rows()` raises `undef` under DREAM. This is the first crash point
when `observer_cli:start/0` calls `check_auto_row/0`:

```erlang
check_auto_row() ->
    case io:rows() of
        {ok, _} -> true;
        {error, _} -> false  %% catches enotsup but NOT undef
    end.
```

C BEAM returns `{error, enotsup}` (headless), which the guard handles.
DREAM raises `undef` (stdlib `io` module not loaded / `io:rows/0` not
dispatched), which is uncaught and crashes `observer_cli:start/0`
immediately.

## Concrete blockers and dependency chain

### Blocker 1: `io:rows/0` -- undef (first crash)

**Severity:** crash on startup, blocks all of observer_cli.

`io:rows/0` is an Erlang module function defined in OTP's
`lib/stdlib/src/io.erl`. It sends `{get_geometry, rows}` to the
group_leader and returns `{ok, N}` or `{error, enotsup}`. DREAM does
not load the OTP stdlib at v0.6, so the call raises `undef`.

Fix: implement `io:rows/0` and `io:columns/0` as BIFs that return
`{error, enotsup}` (the headless-terminal value). This is the same
answer C BEAM gives on a non-tty stdout. No `user_drv` dependency;
this is just a constant-result stub.

**Dependency chain:** `observer_cli:check_auto_row/0` ->
`io:rows/0` -> needs either OTP stdlib loaded or a DREAM BIF stub.

### Blocker 2: `erlang:system_info({wordsize, internal|external})` -- badarg

**Severity:** crash in `observer_cli_system:sys_info/1` (system dashboard).

The dispatch in `dreamvm-interp/src/lib.rs` (line 3612) only handles
atom-form keys for `system_info/1` (`Repr::Atom`). Tuple-form keys like
`{wordsize, internal}` and `{wordsize, external}` fall through to `badarg`.

The fix is straightforward: in the `system_info` dispatch arm, also match
`Repr::Tuple` and forward to `system_info_value`. The key strings
`"wordsize_internal"` and `"wordsize_external"` are already handled in
`runtime_system_info.rs`.

**Also missing atom-form keys:**

| Key | OTP returns | DREAM |
|-----|-------------|-------|
| `port_parallelism` | `false` or `true` | badarg |
| `multi_scheduling` | `enabled` | badarg |
| `kernel_poll` | `true` | badarg |
| `threads` | `true` | badarg |
| `system_architecture` | `"x86_64-pc-linux-gnu"` | badarg |
| `alloc_util_allocators` | list of allocator atoms | badarg |
| `{allocator_sizes, List}` | allocator proplist | badarg (tuple form) |

These are used by `observer_cli_system:sys_info/1` (allocator dashboard
tab). Missing them prevents the System/Allocator view.

### Blocker 3: `ets:info(NonexistentTable, Key)` returns `badarg` instead of `undefined`

**Severity:** incorrect behaviour (BEAM-compat bug), causes mnesia check
in `observer_cli_lib:render_menu/2` to crash.

```erlang
render_menu(Type, Text) ->
    MnesiaTitle = case ets:info(schema, owner) of
        undefined -> "";
        _ -> "Mnesia(M)"
    end, ...
```

When `schema` table does not exist, OTP returns `undefined`. DREAM's
`shim_info_2` propagates `EtsError::NoSuchTable` through
`into_exception()` which maps all non-`SystemLimit` errors to `badarg`.

Fix: in `shim_info_1` and `shim_info_2`, map `EtsError::NoSuchTable`
to `Ok(atom_term("undefined"))` instead of `Err(badarg)`. OTP source:
`erl_db.c::ets_info_2` returns `am_undefined` for missing tables.

### Blocker 4: Missing `recon` dependency at runtime

observer_cli's process-list views delegate to `recon:proc_count/2`,
`recon:proc_window/3`, and `recon:info/2`. The `recon` library compiles
cleanly under Erlang 26 and its BEAM files can be pre-loaded via `-pa`.
But DREAM does not auto-discover external library paths. A probe runner
must supply `--pa /path/to/recon/ebin`.

`recon` itself uses `erlang:processes/0`, `process_info/2` with a wide
key set, and `erlang:statistics/1` -- all of which appear functional in
DREAM (probe confirms `processes()` and multi-key `process_info` work).

### Blocker 5: `erlang:statistics(scheduler_wall_time)` -- `undefined` always

observer_cli's scheduler-usage panel calls
`erlang:system_flag(scheduler_wall_time, true)` then polls
`erlang:statistics(scheduler_wall_time)`. DREAM wires the flag via
`wall_time_enabled` in the VM registry, but the wall-time accumulators
(`active_us`, `total_us`) are not updated by the scheduler loop at v0.6.
Result: always `undefined`. Observer_cli detects this and falls back to
the "disabled" display branch -- not a crash, but the scheduler-usage
bar is always blank.

**Not a blocker for functionality, but a known gap.**

## Dependency chain to `user_drv` / `file_server_2`

observer_cli does NOT require `user_drv`. The TUI rendering uses
`io:put_chars/1` and `io:format/2` (both implemented in DREAM), and
the terminal detection (`io:rows/0`) gracefully falls back to a fixed
row count when `{error, _}` is returned. There is no `user_drv` or
`file_server_2` dependency in the non-interactive data path.

The chain is:

```
observer_cli:start/0
  -> check_auto_row/0          [blocker: io:rows undef]
  -> observer_cli_lib:render_menu
     -> ets:info(schema,owner) [blocker: badarg vs undefined]
  -> get_stable_system_info/0
     -> erlang:system_info(port_parallelism) [blocker: badarg]
  -> observer_cli_system:sys_info/1
     -> erlang:system_info({wordsize, internal}) [blocker: tuple-form]
     -> erlang:system_info(alloc_util_allocators) [blocker: missing key]
  -> recon:proc_count/2        [needs --pa recon_ebin]
```

None of these require `file_server_2`. The `file_server_2` dependency
only arises if observer_cli tries to load additional code at runtime
(e.g., remote node mode with `recon:remote_load/1`) -- not in the
local single-node path.

## BIF surface exercised by observer_cli

### Core data BIFs (working in DREAM)

- `erlang:processes/0`, `erlang:processes_iterator/0`,
  `erlang:processes_next/1`
- `erlang:process_info/2` -- multi-key form
  (`[group_leader, memory, reductions, message_queue_len]`)
- `erlang:process_info/2` -- single-key forms:
  `memory`, `message_queue_len`, `reductions`, `current_function`,
  `group_leader`, `registered_name`, `dictionary`, `initial_call`,
  `current_stacktrace`
- `erlang:system_info/1` -- atom-form keys:
  `otp_release`, `system_version`, `process_count`, `process_limit`,
  `port_count`, `port_limit`, `ets_limit`, `atom_limit`, `atom_count`,
  `schedulers`, `schedulers_online`, `logical_processors*`,
  `dist_buf_busy_limit`, `thread_pool_size`, `smp_support`, `version`
- `erlang:statistics/1` -- all eight keys used by observer_cli are
  dispatched in DREAM (`total_active_tasks`, `context_switches`,
  `reductions`, `io`, `garbage_collection`, `run_queue`,
  `scheduler_wall_time`, `wall_clock`)
- `erlang:memory/0`
- `erlang:system_flag(scheduler_wall_time, Bool)`
- `erlang:send_after/3`, `erlang:cancel_timer/1`
- `erlang:make_ref/0`, `erlang:process_flag/2`
- `ets:all/0`, `ets:info/1` (by tid)
- `whereis/1`
- `io:format/2`, `io:put_chars/1`

### BIFs with gaps (blockers above)

- `io:rows/0` -- undef (not a BIF in DREAM; needs stub or stdlib load)
- `erlang:system_info/1` -- tuple-form keys (`{wordsize, _}`,
  `{allocator_sizes, _}`)
- `erlang:system_info/1` -- missing atom keys:
  `port_parallelism`, `multi_scheduling`, `kernel_poll`, `threads`,
  `system_architecture`, `alloc_util_allocators`
- `ets:info/2` -- `NoSuchTable` returns `badarg` instead of `undefined`

### BIFs not tested (observer_cli sub-views)

- `recon_alloc:cache_hit_rates/0`, `recon_alloc:average_block_sizes/1`,
  `recon_alloc:sbcs_to_mbcs/1` -- allocator introspection (System tab)
- `erlang:dist_get_stat/1` -- distribution queue size (System tab)
- `inet:ntoa/1` -- address formatting (Inet tab)
- `net_kernel:nodes_info/0` -- dist node info (System tab)
- `erlang:port_info/2`, `recon:port_info/2` -- Port tab
- `proc_lib:translate_initial_call/1` -- process label display

## Recommended fix order

1. **`io:rows/0` stub** -- one-liner BIF returning `{error, enotsup}`.
   Unblocks the startup crash. (Alternatively, implement as an atom
   `enotsup` response in `parse_cmd` or a dispatch override.)

2. **`ets:info/2` NoSuchTable -> `undefined`** -- fix `shim_info_2` (and
   `shim_info_1`) to return `Ok(atom_term("undefined"))` for
   `EtsError::NoSuchTable`. BEAM-compat fix, straightforward.

3. **`system_info/1` tuple-key dispatch** -- extend the dispatch arm in
   `dreamvm-interp/src/lib.rs` to handle `Repr::Tuple` arg for
   `{wordsize, internal|external}` and `{allocator_sizes, AllocList}`.

4. **`system_info/1` missing atom keys** -- add `port_parallelism`,
   `multi_scheduling`, `kernel_poll`, `threads`, `system_architecture`,
   `alloc_util_allocators` to `runtime_system_info.rs`. These are static
   or trivially computable values.
