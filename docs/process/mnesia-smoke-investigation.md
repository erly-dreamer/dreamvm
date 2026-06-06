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

## B1 -- scheduler deadlock during `mnesia_tm:init` (FIXED + RESIDUE)

**Symptom (observed)**: after booting kernel + stdlib and calling `mnesia:start()`,
the DREAM scheduler drained at ~120 `run_one()` slots. Every process was
simultaneously in `Waiting` state. `mnesia_tm` was registered but its mailbox
held one message: `{Ref, info}` (a `#tidstore{store=32}` alias ref sent by
`mnesia_tm:get_info/1` to itself).

**Root cause (confirmed)**: `erlang:setelement/3` was absent from DREAM's BIF
table. `mnesia_schema:do_set_schema/2` calls `wild/2` at line 279 of
mnesia_schema.erl: `setelement(1, Wp0, RecName)`. The missing BIF raised
`error:undefined`, which propagated through `mnesia_sp:init_proc`'s catch
block to `mnesia_monitor:terminate_proc` (non-shutdown/kill reason) to
`mnesia_lib:fatal`. `fatal` called `mnesia_tm:get_info(2000)` which sends
`{Alias, info}` to itself (a registered process sends to its own pid) and
blocks in `receive ... after 2000`. The single-step `run_one()` probe loop
returned `Drained` before the 2-second timer fired, making it look like a
"true deadlock".

Confirming trace from the error report logged by `mnesia_lib:report_fatal`:
```
** FATAL ** mnesia_tm crashed: {undefined,
  [{erlang, setelement, 3, []},
   {mnesia_schema, do_set_schema, 2, []},
   ...]}
```

**Fix shipped**: `erlang:setelement/3` added to
`crates/dreamvm-bif-erlang/src/stdlib.rs`. OTP source: `bif.c setelement_3`
(line 3072). Returns a new tuple with element at 1-based position `Index`
replaced by `Value`.

**OTP source refs**:
- `mnesia_schema.erl:279` -- `wild/2` calls `setelement(1, Wp0, RecName)`
- `mnesia_schema.erl:227-228` -- `do_set_schema/2` calls `wild/2`
- `mnesia_lib.erl:973-979` -- `fatal/2` body
- `mnesia_tm.erl:2227-2241` -- `get_info/1` self-send pattern
- `mnesia_kernel_sup.erl:40-53` -- supervisor order; mnesia_rpc is child 6

**Status after fix**: `mnesia:start()` completes (all 9 `mnesia_kernel_sup`
workers start). The probe now fails at the NEXT step: `mnesia:create_table`.

## B1 residue -- `create_table` fails with wrong Tab name

**Symptom**: after the setelement fix, `mnesia:create_table(my_tab, ...)` returns
`{aborted, {already_exists, {tidstore, 32, [], 1}}}`. The tuple
`{tidstore, 32, [], 1}` is a `#tidstore{store=32}` record (ETS table ID 32).
In `make_create_table/1` (`mnesia_schema.erl:1549-1551`), `Tab = Cs#cstruct.name`
should be `my_tab` but is returning the `#tidstore` record.

**Analysis**: `verify(false, check_if_exists(Tab), {already_exists, Tab})` fires
with `Tab = {tidstore, 32, [], 1}`. Since the abort reason includes `Tab`, and
`Tab = Cs#cstruct.name`, the `Cs` variable at the point of `make_create_table`
must have a `#tidstore` record at its name-field position. This is inconsistent
with `list2cs/2` which builds the cstruct correctly (confirmed via BEAM
disassembly: the `put_tuple2` in list2cs/2 places the Name from Y(21) at
position 1 of the cstruct tuple, and Y(21) is updated to `lists:sort(UserProps)`
before the put_tuple2).

**Suspected cause**: Y-register state corruption between `do_create_table_1`
and `make_create_table` during the single-threaded scheduling of the
schema_coordinator process. The exact mechanism is not yet pinpointed;
candidates are:
1. A DREAM bug in how `{init_yregs, [...]}` interacts with the Y-stack after
   `{call_last}` tail calls (possibly wrong y_top at the `lists:sort` calls
   that populate Y(21) in list2cs/2).
2. A misidentified `Cs` variable at the call site for `make_create_table` --
   the BEAM register that holds `Cs` may be overwritten by an intermediate
   result between `do_create_table_1`'s `get_tid_ts_and_lock` return and the
   `make_create_table` call.

**How to confirm**: add DREAM-level Y-register tracing at the `put_tuple2`
instruction in list2cs/2 (or a targeted `eprintln!` in `op_put_tuple` gated
on tuple size == 20 with tag == cstruct) and re-run the probe. The expected
tuple is `{cstruct, my_tab, set, [nonode@nohost], ...}`. If the name field is
wrong, it confirms the Y-register state at that instruction.

**Estimated chunk size**: S-M (1 session). The setelement fix is the gate-level
change; this residue is the next actionable item for B1 green smoke.

**OTP source refs for residue**:
- `mnesia_schema.erl:1549-1551` -- `make_create_table/1` -> `Tab = Cs#cstruct.name`
- `mnesia_schema.erl:1534-1541` -- `do_create_table/1` -> `api_list2cs` -> `Cs`
- `mnesia_schema.erl:793-886` -- `list2cs/2` body; critical put_tuple2 at line 875
- `mnesia_schema.erl:1544-1547` -- `do_create_table_1/1`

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
| B1 | Missing `erlang:setelement/3` BIF (FIXED) | `mnesia_schema.erl:279`, `bif.c:3072` | XS | Standalone |
| B1r | `create_table` wrong Tab name (`#tidstore` instead of `my_tab`) | `mnesia_schema.erl:1549-1551`, `list2cs/2` put_tuple2 | S-M | Standalone |
| B2 | `file_server_2` absent for `disc_copies` / disk I/O | `mnesia_tm.erl:107-112`, `kernel/file.erl:3024` | XL | Chain A `file_server_2` |
| B3 | `dets` absent for `disc_only_copies` / schema.DAT | `mnesia_schema.erl:538-560`, `mnesia_lib.erl:1384` | XL | Chain A `file_server_2` |

## Order of attack

1. **B1r next** (setelement fix landed): trace Y-register state at `put_tuple2`
   in `list2cs/2` to find why `Cs#cstruct.name` returns a `#tidstore` record
   instead of `my_tab`. Fix the underlying DREAM interpreter bug. Once
   `create_table` passes, attempt write and read transactions. All three mnesia
   smoke steps (start, create_table, transactions)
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
- mnesia supervisor tree starts through all 9 workers (after setelement fix)
- `schema_location=ram` avoids disk_log/dets/file_server_2 entirely for the
  `mnesia:start()` path (the ram-only schema branch is correctly taken)
- `erlang:setelement/3` (fixed: adds `dreamvm-bif-erlang/src/stdlib.rs`)
