# dets readiness investigation

<!-- STATUS: RESOLVED -->
<!-- All blockers B1-B10 listed in this doc are confirmed closed. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

All blockers B1-B10 documented below were fixed during the original
investigation session (2026-06-06). The final blocker (B10:
`op_apply_last` tail-call frame bug) was root-caused and fixed in the
same session. The probe `dets_open_insert_lookup_close` now passes on
the regular gate (not `#[ignore]`). dets open/insert/lookup/close with
a ram-backed table works end-to-end under DREAM. Disc-backed dets
(B3 file_io_server streaming) is tracked in the Chain A remainder in
`docs/process/backlog.md`.

---

Date: 2026-06-06 (initial); updated 2026-06-06 (re-probe after B2 + new blockers)

## Summary

dets:open_file now succeeds (kernel_safe_sup is registered and file I/O works).
dets:insert fails with `{file_error, Filename, badarg}` inside dets_v9's
write_cache -> eval_work_list -> slot_position path.  The badarg comes from
slot_position calling `get_arrpart/1` (which reads the process dictionary) and
then doing arithmetic on the result.

Suspected root cause: `erlang:is_integer/1` guard check failing inside
slot_position or related macro expansions, causing arithmetic to be applied to
a non-integer term.  Investigation is ongoing.

---

## Re-probe after B2 landing

Commit a8a9061c ("interp+sched: wire init:run_on_load_handlers/0; assert
file_server_2 registered after kernel boot") marked B2 green -- it verified that
file_server_2 registers after ensure_all_started(kernel).  However, the original
dets_probe only called dets_probe:run/0 without first booting the OTP kernel, so
kernel_safe_sup was never registered in that probe's context.

Fix applied: dets_probe now runs the full AC boot sequence (same as
phase3_otp_ac_kernelprocess_boot) before calling dets_probe:run/0.  This brings
up kernel_safe_sup as a side-effect of kernel_sup startup.

phase3_otp_ac_kernelprocess_boot was extended with Assertion 6: verifies that
kernel_safe_sup is registered after ensure_all_started(kernel).  It passes.

---

## Probe

```erlang
-module(dets_probe).
-export([run/0]).

run() ->
    File = "/tmp/dream_dets_probe.dets",
    _ = file:delete(File),
    {ok, my_dets} = dets:open_file(my_dets, [{file, File}]),
    ok = dets:insert(my_dets, {k, v}),
    [{k, v}] = dets:lookup(my_dets, k),
    ok = dets:close(my_dets),
    ok.
```

Source: `crates/dreamvm-test-fixtures/sources/dets_probe.erl`
Rust harness: `crates/dreamvm/tests/dets_probe.rs`

Run (explicitly, since `#[ignore]`d):

```
cargo test -p dreamvm --test dets_probe dets_open_insert_lookup_close -- --ignored
```

---

## Infrastructure fixes landed during this investigation

The following BIFs and infrastructure gaps were discovered and fixed:

### BIFs added to dreamvm-bif-erlang

| BIF | Module | Notes |
|-----|--------|-------|
| `make_tuple/2` | erlang | Creates tuple of N elements all set to InitialValue |
| `make_tuple/3` | erlang | Creates tuple with positional overrides from InitList |
| `setelement/3` | erlang | Returns copy of tuple with element N replaced |
| `external_size/1` | erlang | Returns ETF encoding size (= byte_size(term_to_binary(T))) |
| `external_size/2` | erlang | Same with options |

`erlang:monotonic_time/1` was also fixed to accept `pos_integer()` units
(e.g. 1000000 for microseconds) in addition to named atom units.

### Interpreter fixes

`file:pwrite/2`, `file:pwrite/3`, `file:pread/2`, `file:pread/3` now have
an async-aware intercept in `try_intercept_file` that dispatches to the
corresponding `prim_file:*` BIFs and handles `BifReturn::Trap` correctly.
Previously these fell through to `file.beam` which could not handle DREAM's
`Repr::Resource` fd descriptor.

### BootExecutor fix

`drive_until_exit` now retries with a 1 ms sleep when `Drained` is returned
but `TrapWaiting` processes exist.  Without this, async file I/O during boot
(pwrite/pread traps) would cause the scheduler to wedge.

### dets_probe test restructure

The probe boot script now includes the full OTP AC boot sequence before calling
`dets_probe:run/0`, matching real OTP boot order and ensuring kernel_safe_sup
is up.  A tokio multi-thread runtime is created for the probe thread so async
BIF traps can spawn their blocking tasks.

### phase3_otp_ac_kernelprocess_boot extension

Assertion 6 added: verifies kernel_safe_sup is registered after
ensure_all_started(kernel).  Passes green.

---

## Current failure (after all above fixes)

```
dets:insert(my_dets, {k, v})
  -> finsert(Head, [{k,v}])
     -> catch update_cache(Head, [{k,v}], insert)
        -> update_cache(Head, [{insert, [{k,v}]}])
           RAISES error:badarg  (BIF invisible in stack trace)
        -> caught as {'EXIT', {badarg, [{dets, update_cache, 2, []}...]}}
  -> bug_found: {error, {dets_bug, my_dets, {insert, [{k,v}]},
                          {'EXIT', {badarg, ...}}}}
```

The error propagates as:
```
{error, {file_error, "/tmp/dream_dets_probe.dets", badarg}}
```

This comes from `corrupt_file` being called after `file:pwrite` or `file:pread`
returns `{error, badarg}` as a value (not an exception).  The `{error, badarg}`
return value means `file.beam`'s catch-all pattern `pwrite(_, _) -> {error,
badarg}` fired, which means the fd or bins argument didn't match the
`#file_descriptor{module=Module}` pattern.

---

## Analysis of current blocker

The insert path calls `write_cache` which calls `eval_work_list` which calls
`dets_utils:pread(SlotPositions, Head)`.  `SlotPositions` comes from
`slot_position(S)` which reads the process dictionary:

```erlang
slot_position(S) ->
    SegNo = ?SLOT2SEG(S),
    PartPos = ?SEGARRADDR(?SEG2SEGARRPART(SegNo)),
    Part = get_arrpart(PartPos),      % <- get(PartPos)
    Pos = ?SEGPARTADDR(Part, SegNo),  % <- arithmetic on Part
    get_segp(Pos) + (?SEGOBJSZ * ?REM2(S, ?SEGSZP)).
```

If `get_arrpart(PartPos) = get(PartPos)` returns `undefined` (key not in
the process dictionary), then `?SEGPARTADDR(undefined, SegNo)` does
arithmetic on an atom, raising `badarg`.

The process dictionary is populated by `dets_v9:initiate_file` (for a new
file) during `init_parts` -> `alloc_part` -> `arrpart_cache` and
`init_segments` -> `alloc_seg` -> `segp_cache`.  For a new file,
`cache_segps` is NOT called from `fopen_init_file`; the init-time
`arrpart_cache`/`segp_cache` calls must be sufficient.

Hypothesis: the process dictionary entries set by `arrpart_cache`/`segp_cache`
during `initiate_file` are either:
  (a) not persisting across the `pwrite` async trap-resume cycles in
      `initiate_file`, OR
  (b) being cleared by `erase()` after the segment allocation.

The `erase()` in `initiate_file` (OTP: `dets_v9.erl` around line 375) clears
the dictionary and restores only entries where at least one of K or V is
NOT an integer.  It intentionally discards all integer-keyed entries from
BEFORE the alloc calls, but the `arrpart_cache`/`segp_cache` calls come AFTER
`erase()`, so they should survive.

The trap-resume path: DREAM's scheduler preserves `ProcessImpl::pdict` when a
process parks on a `BifReturn::Trap` future.  The pdict is part of the task
state.  There should be no loss across the async file write.

Remaining suspect: the dets gen_server process that runs `initiate_file` also
runs subsequent `insert` calls.  If `initiate_file` runs in a DIFFERENT process
from subsequent operations (e.g. due to a `spawn` or `proc_lib:start_link`
interaction), the pdict would not carry over.

---

## Investigation needed

1. Verify whether the badarg is from `slot_position` (pdict miss) or
   from a different BIF in the `update_cache` path.

2. Check if the dets gen_server process that executed `initiate_file` is the
   SAME process that handles the insert gen_server call.  In OTP, the dets
   table process is spawned via `proc_lib:start_link` and keeps its state
   across handle_call invocations.  Confirm DREAM's gen_server implementation
   preserves pdict between calls.

3. Check whether `file:pwrite/2` (called during the insert's write_cache path)
   is going through the DREAM async intercept or falling through to `file.beam`
   and hitting the catch-all.  The {file_error, ..., badarg} form suggests
   the catch-all fires, meaning the fd isn't matching the
   `#file_descriptor{module=Module}` pattern.

4. Add targeted trace logging (temporarily) to `try_intercept_file` to confirm
   whether `file:pwrite/2` is being intercepted.

---

## OTP call chain (original)

```
dets:open_file(my_dets, [{file, "/tmp/..."}])
  -> dets_server:call({open, my_dets, OpenArgs})
     -> dets_server:ensure_started()
        -> supervisor:start_child(kernel_safe_sup, DetsSupSpec)   [now works]
        -> supervisor:start_child(kernel_safe_sup, DetsServerSpec)
  -> dets:istart_link/1
  -> dets:internal_open/3
  -> dets_utils:open/2
  -> file:open(File, [raw, binary, read, write])
  -> dets_v9:initiate_file/11                               [works: file written]
  -> [returns {ok, Head}]

dets:insert(my_dets, {k, v})                                [FAILS]
  -> gen_server:call(my_dets, {insert, [{k,v}]})
  -> dets:finsert/2
  -> dets:update_cache/3 -> update_cache/2
  -> dets_v9:write_cache/1  (cache threshold crossed)
  -> dets_v9:eval_work_list/2
  -> dets_utils:pread/2     (or slot_position badarg)
  -> FAILS with badarg
```

---

## Blockers summary

| # | Blocker | Status | Notes |
|---|---------|--------|-------|
| B1 | `prim_file`+`prim_buffer` on_load intercept | RESOLVED | Was a no-op for OTP 29 (uses -nifs not -on_load) |
| B2 | `file_server_2` + `kernel_safe_sup` registered | RESOLVED | Verified: both register after ensure_all_started(kernel) |
| B3 | `file_io_server` Pid-based IoDevice | OPEN | NOT on dets path (dets uses raw mode) |
| B4 | Probe missing AC boot sequence | RESOLVED | Probe now boots AC+kernel before calling dets |
| B5 | tokio runtime missing in probe thread | RESOLVED | Probe creates multi-thread runtime; thread enters it |
| B6 | `file:pwrite/2` async intercept | RESOLVED | Added async-aware intercept in try_intercept_file |
| B7 | `make_tuple/2`, `setelement/3`, `external_size/1` | RESOLVED | Added BIFs |
| B8 | `monotonic_time/1` integer unit | RESOLVED | Added pos_integer() unit handling |
| B9 | BootExecutor `Drained` with TrapWaiting | RESOLVED | Added 1ms sleep-retry in drive_until_exit |
| B10 | dets:insert write_cache path | RESOLVED | `op_apply_last` BIF Term/Trap used `ip+1` instead of popping the call stack; fix in dreamvm-interp |

All blockers resolved.  The full open_file -> insert -> lookup -> close probe passes.

Run probe:

```
cargo test -p dreamvm --test dets_probe dets_open_insert_lookup_close
```

---

## Root cause for B10 (post-mortem)

The `{file_error, Filename, badarg}` error during dets:close/sync/info came
from `file:position(Fd, eof)` returning `{error, badarg}` as a value.

`file.erl`'s `position/2` dispatches `Module:position(Handle, At)` via
`apply_last 2 0` (a BEAM tail call to `prim_file:position/2`).

`op_apply_last` in the interpreter incorrectly used `ip+1` as the
`resume_ip` for both `BifReturn::Term` and `BifReturn::Trap` returns from
the BIF dispatch.  `ip+1` points to the `{error,badarg}` catch-all label
inside `file.erl`'s `position/2` (label 185: `move {literal,{error,badarg}}
x[0]` + `return`), rather than returning to the actual caller
(`dets_utils:position`).

The same bug affected `file:close/1` and `file:pread/2` (the `apply_last`
path in `file.beam`), but the close/pread/pwrite intercepts in
`try_intercept_file` fire BEFORE `file.beam` is reached for those functions,
so the `apply_last` bug was never triggered for them.  Only `file:position`
fell through to `file.beam`'s `apply_last` path.

Fix: `op_apply_last`'s `BifReturn::Term` arm now calls `tail_return_step()`
(pops the call stack, returns to the caller's continuation) and
`BifReturn::Trap` pops the frame and records `frame.return_ip` as
`resume_ip`, matching `op_call_ext_only`'s existing behavior.
