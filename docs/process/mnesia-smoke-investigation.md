# mnesia smoke investigation

Empirical smoke run of mnesia against DREAM. Objective: document how far DREAM
gets with a minimal mnesia session and what blocks.

## Probe

The probe is committed at
`crates/dreamvm/tests/mnesia_smoke_probe.rs`
(permanently `#[ignore]`d diagnostic, not a gate). The Erlang code it drives:

```erlang
-module(mnesia_smoke_probe).
-export([run/0]).
run() ->
    %% mnesia depends on [kernel, stdlib]. Start stdlib before mnesia:start().
    case application:ensure_all_started(stdlib) of
        {ok, _} -> ok;
        {error, StdlibErr} -> erlang:error({stdlib_start_failed, StdlibErr})
    end,
    %% Use ram schema to avoid disk_log / dets / file_server_2.
    application:set_env(mnesia, schema_location, ram),
    case mnesia:start() of
        ok -> ok;
        {error, {already_started, mnesia}} -> ok;
        {error, StartErr} -> erlang:error({mnesia_start_failed, StartErr})
    end,
    case mnesia:create_table(my_tab, [{attributes, [k, v]}]) of
        {atomic, ok} -> ok;
        {aborted, CreateErr} -> erlang:error({create_table_failed, CreateErr})
    end,
    case mnesia:transaction(fun() -> mnesia:write({my_tab, k1, v1}) end) of
        {atomic, ok} -> ok;
        {aborted, WriteErr} -> erlang:error({write_failed, WriteErr})
    end,
    case mnesia:transaction(fun() -> mnesia:read({my_tab, k1}) end) of
        {atomic, [{my_tab, k1, v1}]} -> pass;
        {atomic, Other} -> erlang:error({unexpected_read, Other});
        {aborted, ReadErr} -> erlang:error({read_failed, ReadErr})
    end.
```

Run method: boot kernel via `BootExecutor` (same as phase3 probe), then spawn
the probe with `schema_location=ram` and drive the scheduler.

## First failure mode

Without starting stdlib first, `mnesia:start()` returns
`{error, {not_started, stdlib}}`. mnesia's `.app` file lists
`{applications, [kernel, stdlib]}` (`mnesia/src/mnesia.app.src:59`); the AC
checks that all listed apps are running before starting mnesia.

**Fix**: call `application:ensure_all_started(stdlib)` before `mnesia:start()`.
Probe already does this. stdlib starts cleanly under DREAM (the known prim_tty
NIF gap causes `standard_error_sup` to restart once but does not block stdlib).

## B1 -- scheduler deadlock during `mnesia_tm:init`

**Symptom**: after booting kernel + stdlib and calling `mnesia:start()`, the
DREAM scheduler drains at ~120 `run_one()` slots. It is a true deadlock (not
starvation): every process is simultaneously in `Waiting` state with no pending
messages or runnable processes.

**Registered names at drain**: all mnesia workers through `mnesia_tm` are up
(`mnesia_event`, `mnesia_ext_sup`, `mnesia_kernel_sup`, `mnesia_monitor`,
`mnesia_subscr`, `mnesia_locker`, `mnesia_recover`, `mnesia_tm`). Missing:
`mnesia_rpc`, `mnesia_checkpoint_sup`, `mnesia_controller`, `mnesia_late_loader`.

**Interpretation**: `mnesia_kernel_sup` starts its nine workers in order
(`mnesia_kernel_sup.erl:43-51`). `mnesia_rpc` is worker 6, immediately after
`mnesia_tm`. The kernel_sup is blocked in `proc_lib:start_link` awaiting the
`proc_lib:init_ack` from `mnesia_tm`. `mnesia_tm` is registered (step 1 of
its `init`) but has not yet reached the `proc_lib:init_ack` call at line 129.

**Drain trace pattern**: in the final 60 `run_one()` results before drain,
`mnesia_tm` (the `mnesia_sp` process wrapping it) alternates Yielded/Waiting
with:
- `global_name_server` -- for `global:set_lock` + `global:del_lock` multi_calls
  inside `lock_schema()` / `unlock_schema()` (`mnesia_lib.erl:1376-1381`,
  `mnesia_schema.erl:495-499`)
- `mnesia_monitor` -- for `mnesia_monitor:mktab(schema, ...)` and
  `mnesia_monitor:init()` gen_server calls
- `mnesia_locker` -- TWO write-lock requests visible, indicating a
  `schema_transaction` is in progress inside `mnesia_tm:init`

A `schema_transaction` spawns a `schema_coordinator` process that sends
`start_outer` to `mnesia_tm`, gets a transaction ID, then calls
`wlock_table(schema)` which sends to the locker
(`mnesia_schema.erl:680-691`, `mnesia_controller.erl:514-523`,
`mnesia_locker.erl:845-846`). This is consistent with the locker activity in
the trace. The exact call site within `mnesia_tm:init` that initiates this
schema_transaction requires Rust-level message tracing to pin precisely.

**OTP source refs**:
- `mnesia_tm.erl:88-130` -- full `init/1` body
- `mnesia_schema.erl:151-172` -- `init(IgnoreFallback)` -> `read_schema` ->
  `lock_schema` -> `init_backends`
- `mnesia_lib.erl:1376-1378` -- `lock_table(Tab)` -> `global:set_lock`
- `global.erl:632-648` -- `set_lock/3` with infinity retries
- `mnesia_kernel_sup.erl:40-53` -- supervisor order; mnesia_rpc is child 6

**Root cause hypothesis**: some interaction in `mnesia_schema:init` (called from
`mnesia_tm:init`) either triggers a `schema_transaction` directly or via a
path that sends to `mnesia_tm` before it is ready to receive, causing the
single-threaded DREAM scheduler to deadlock. The `gen_server:multi_call` +
alias routing path itself works correctly when exercised from a standalone
process (verified in the probe: `global:set_lock` and `global:del_lock` both
return normally from the probe process). The bug manifests specifically when
the same path runs inside `mnesia_sp:init_proc`.

**Estimated chunk size**: M (1-2 sessions). Requires adding per-message
tracing (Rust-level) to identify the exact IPC that causes the deadlock, then
fixing the scheduling model or the message delivery at that point.

## B2 -- `file_server_2` gate for disc_copies

Not reached in this probe (`schema_location=ram` avoids disk). If disc_copies
storage is needed, `mnesia_tm:init` would call `mnesia_dumper:opt_dump_log`
which opens `disk_log` files (`mnesia_dumper.erl:131-132`). `disk_log:open`
calls `file_server_2` indirectly via `prim_file`.

`file_server_2` is itself gated on Chain A (real OTP AC boot + `file_server_2`
phase). This is the same blocker documented in `plan.md` for the broader v0.6
file I/O chain.

**OTP source refs**:
- `mnesia_tm.erl:107-112` -- the `use_dir()` branch that opens disk_log
- `mnesia_dumper.erl:127-132` -- `perform_dump` -> `scan_decisions` -> opens
  disk_log logs
- `mnesia_log.erl:57-64` -- disk_log is the backing format for all transaction
  logs
- `kernel/src/file.erl:3024-3029` -- `file:read_file_info` (without `raw`)
  calls `gen_server:call(file_server_2, ...)`, blocking if `file_server_2` is
  down

**Estimated chunk size**: XL -- gated on Chain A `file_server_2` phase. Not
actionable until that lands.

## B3 -- `dets` gate for disc_only_copies and schema persistence

Not reached in this probe. `disc_only_copies` tables use `dets` directly for
storage. `dets:open_file` also requires a working file I/O path (via
`file_server_2`).

`mnesia_schema:read_disc_schema` (`mnesia_schema.erl:538-560`) opens the
`schema.DAT` file via `dets`. `mnesia_monitor:unsafe_open_dets` and
`open_dets` (`mnesia_monitor.erl:351-378`) wrap `dets:open_file`.

**OTP source refs**:
- `mnesia_schema.erl:538-560` -- `read_disc_schema` -> dets open of
  `schema.DAT`
- `mnesia_monitor.erl:351-378` -- `open_dets` / `unsafe_open_dets` handlers
- `mnesia_lib.erl:1384-1392` -- `dets_sync_open` wraps `dets:open_file`

**Estimated chunk size**: XL -- same dependency chain as B2 (file_server_2
first, then dets).

## Per-blocker summary

| ID | Blocker | OTP file:line | Chunk | Gate |
|----|---------|---------------|-------|------|
| B1 | Scheduler deadlock in `mnesia_tm:init` schema lock path | `mnesia_tm.erl:88-130`, `mnesia_schema.erl:151-172`, `mnesia_lib.erl:1376` | M | Standalone |
| B2 | `file_server_2` absent for `disc_copies` / disk I/O | `mnesia_tm.erl:107-112`, `kernel/file.erl:3024` | XL | Chain A `file_server_2` |
| B3 | `dets` absent for `disc_only_copies` / schema.DAT | `mnesia_schema.erl:538-560`, `mnesia_lib.erl:1384` | XL | Chain A `file_server_2` |

## Order of attack

1. **B1 first**: add Rust-level IPC tracing in the scheduler to identify the
   exact message that creates the deadlock during `mnesia_tm:init`. Once the
   site is known, the fix is likely small (message ordering or a missing BIF
   path). All three mnesia smoke steps (start, create_table, transactions)
   require B1 to be green.

2. **B2/B3 after Chain A**: both disc storage variants gate on `file_server_2`
   which is the next hard blocker in the `plan.md` AC boot chain. File the
   disc_copies and dets gaps in the backlog as CONTINGENT on Chain A; do not
   attempt them independently.

## What works

- `gen_server:multi_call` + alias routing to `global_name_server` (verified)
- `global:set_lock` / `global:del_lock` round-trips (verified)
- `proc_lib:start_link` with `proc_lib:init_ack` `{ack, Pid, Return}` matching
  (verified)
- `application:ensure_all_started(stdlib)` boots stdlib cleanly
- mnesia supervisor tree starts through `mnesia_tm` (9 of 9 workers start up to
  and including mnesia_tm before the deadlock)
- `schema_location=ram` avoids disk_log/dets/file_server_2 entirely for the
  `mnesia:start()` path (the ram-only schema branch is correctly taken)
