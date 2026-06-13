# mnesia smoke investigation

<!-- STATUS: RESOLVED (ram schema path) -->
<!-- B1/B1r/B1r2 (setelement/3, caller_y_top, HO BIF tail-call frame) all
     confirmed fixed. The probe passes: start + create_table + write txn +
     read txn with schema_location=ram. Commit "probe(mnesia): full green
     smoke -- start + create_table + write + read".
     B2/B3 (disc_copies/disc_only_copies via file_server_2 / dets) remain
     open; gated on Chain-A. Chain-A has since landed (file_server_2 +
     file_io_server), making disc storage paths now potentially unblocked
     but not yet probed. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (ram schema path)**

The ram-schema smoke (B1/B1r/B1r2 all fixed) passes on the regular gate.
Commit "probe(mnesia): full green smoke -- start + create_table + write +
read" confirmed this. Chain-A has since landed, which unblocks disc storage
paths (B2/B3) in principle -- but disc smoke probes have not been run since
Chain-A landed. Track disc-schema mnesia coverage in the backlog; the
investigation body below is preserved as engineering record.

---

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

## B1 residue -- `create_table` fails with wrong Tab name (FIXED by caller_y_top fix)

**Symptom**: after the setelement fix, `mnesia:create_table(my_tab, ...)` returned
`{aborted, {already_exists, {tidstore, 32, [], 1}}}`. The tuple
`{tidstore, 32, [], 1}` is a `#tidstore{store=32}` record (ETS table ID 32).

**Root cause**: `caller_y_top` was not saved/restored correctly at `call_last`
sites. The Y-register watermark was corrupted between calls, causing the wrong
value to appear as `Tab` in `make_create_table`.

**Fix**: the `caller_y_top` interp fix (separate commit, closed before Phase 13).

**Status after fix**: Tab name is now correctly `my_tab`. The next symptom was
`{aborted, {already_exists, my_tab}}` -- see B1r2 below.

## B1r2 -- `{already_exists, my_tab}` from double-execution (FIXED)

**Symptom**: after the caller_y_top fix, `mnesia:create_table(my_tab, ...)` returns
`{aborted, {already_exists, my_tab}}`.

**Root cause (confirmed)**: `check_if_exists/1` in `mnesia_schema.erl:1573-1584`
ends with a tail call: `call_ext_last 3 {extfunc, ets, foldl, 3} 2`. In DREAM's
`op_call_ext_only`, the ETS HO BIF (`ets:foldl`) path for `ApplyFunCall` returns
did NOT pop the caller's call frame before raising `InterpError::ApplyFunRequested`.

This caused the following double-execution:

1. `make_create_table(Cs)` calls `check_if_exists(my_tab)`.
2. `check_if_exists` tail-calls `ets:foldl(Fun, false, Store)`.
3. DREAM's HO BIF foldl starts, returns `ApplyFunCall` (store has 2 objects).
4. The `check_if_exists` frame was NOT popped -- it stays on the call stack.
5. `resume_ip` was set to `frame.return_ip` (the continuation point in
   `make_create_table` after the call to `check_if_exists`).
6. The fold runs to completion (both lock entries fall through to catch-all,
   final result = `false`). The sentinel fires; `ip = resume_ip`.
7. Execution resumes in `make_create_table` at the right point, `X[0] = false`.
8. `verify(false, false, ...)` passes. `unsafe_make_create_table` is tail-called.
9. `unsafe_make_create_table` runs and returns `[{op, create_table, ...}]`.
10. The return pops a frame -- but the `check_if_exists` frame (never cleaned up)
    is on top. Its `return_ip` points back into `make_create_table`.
11. Execution re-enters `make_create_table` with the return value of
    `unsafe_make_create_table` in `X[0]`.
12. `make_create_table` runs again: calls `check_if_exists(my_tab)`.
13. `check_if_exists` folds over the Store -- which now contains
    `{op, create_table, [{name, my_tab}|_]}` from the first run (just inserted
    by `do_insert_schema_ops` which had received the result of the FIRST
    `make_create_table` call). The fold finds this entry and returns `true`.
14. `verify(false, true, {already_exists, my_tab})` → `mnesia:abort`.

**Investigation trace**: added ephemeral `eprintln!` tracing to
`shim_lookup_element_3` and `snapshot_foldl`. Confirmed:
- `ets:lookup_element(mnesia_gvar, {my_tab, cstruct}, 2)` correctly returns
  `Err(badarg)` -- `existed_before(my_tab)` correctly returns `false`.
- The foldl snapshot of the Store shows 2 lock entries, neither matching the
  `create_table` pattern -- the fold SHOULD return `false`.
- Conclusion: the fold itself was correct; the bug was the leftover frame causing
  `make_create_table` to run a second time against an already-populated Store.

**Fix**: in `op_call_ext_only` ETS HO BIF `ApplyFunCall` arm, pop the caller
frame before raising `ApplyFunRequested` and use the popped frame's `return_ip`
as `resume_ip`. Also applied the same fix to the maps HO BIF arm in the same
function, which had the identical latent bug.

**OTP source refs**:
- `mnesia_schema.erl:1573-1584` -- `check_if_exists/1` body
- `mnesia_schema.erl:1549-1551` -- `make_create_table/1` verify call
- `crates/dreamvm-interp/src/lib.rs` -- `op_call_ext_only` ETS HO BIF arm

**Status**: FIXED. Probe passes all four steps: start, create_table, write
transaction, read transaction.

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
| B1r | `create_table` wrong Tab name -- `caller_y_top` bug (FIXED) | `mnesia_schema.erl:1549-1551`, `list2cs/2` put_tuple2 | S-M | Standalone |
| B1r2 | `{already_exists, my_tab}` -- HO BIF tail-call frame not popped (FIXED) | `mnesia_schema.erl:1573-1584`, `op_call_ext_only` ETS HO BIF arm | S | Standalone |
| B2 | `file_server_2` absent for `disc_copies` / disk I/O | `mnesia_tm.erl:107-112`, `kernel/file.erl:3024` | XL | Chain A `file_server_2` |
| B3 | `dets` absent for `disc_only_copies` / schema.DAT | `mnesia_schema.erl:538-560`, `mnesia_lib.erl:1384` | XL | Chain A `file_server_2` |

## Order of attack

1. **B1/B1r/B1r2 CLOSED**: all three create_table blockers are fixed. The
   ram-schema mnesia smoke (start + create_table + write txn + read txn) passes.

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
- `mnesia:create_table` ram smoke (fixed: B1r caller_y_top + B1r2 HO BIF tail-call frame)
- `mnesia:transaction` write + read (works with ram schema)
