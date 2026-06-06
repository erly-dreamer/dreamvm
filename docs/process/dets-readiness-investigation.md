# dets readiness investigation

Date: 2026-06-06

## Summary

dets is not usable on DREAM. The first failure is `noproc` on
`kernel_safe_sup` -- the supervisor that `dets_server:ensure_started/0`
tries to register children under. `kernel_safe_sup` is a child of
`kernel_sup`, which requires the full Chain A AC boot (file_server_2
phases B1+B2). No dets operation can succeed until those phases land.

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

## First failure

Observed output (reformatted from the raw error term):

```
{exit,
  {noproc,
    {gen_server, call,
      [kernel_safe_sup,
       {start_child,
         {dets_sup,
           {dets_sup, start_link, []},
           permanent, 1000, supervisor, [dets_sup]}},
       infinity]}},
  [
    {gen_server, call, 3, []},
    {dets_server, ensure_started, 0, []},
    {dets_server, call, 1, []},
    {dets, open_file, 2, []},
    {dets_probe, run, 0, []},
    ...
  ]}
```

The exit is `noproc` because `kernel_safe_sup` is not registered.

---

## OTP call chain

```
dets:open_file(my_dets, [{file, "/tmp/..."}])
  -> dets_server:call({open, my_dets, OpenArgs})
     -> dets_server:ensure_started()
        -> whereis(dets) == undefined  (dets server not running)
        -> supervisor:start_child(kernel_safe_sup, DetsSupSpec)
           FAILS: {exit, noproc, ...}
           kernel_safe_sup is not registered
```

`dets_server:ensure_started/0` (OTP source: `lib/stdlib/src/dets_server.erl:238`)
starts two children under `kernel_safe_sup`:

```erlang
ensure_started() ->
    case whereis(?SERVER_NAME) of
        undefined ->
            DetsSup = {dets_sup, {dets_sup, start_link, []}, permanent,
                       1000, supervisor, [dets_sup]},
            _ = supervisor:start_child(kernel_safe_sup, DetsSup),
            DetsServer = {?SERVER_NAME, {?MODULE, start_link, []},
                          permanent, 2000, worker, [?MODULE]},
            _ = supervisor:start_child(kernel_safe_sup, DetsServer),
            ok;
        _ -> ok
    end.
```

`kernel_safe_sup` is registered by `kernel:init/1` as part of `kernel_sup`
startup (OTP source: `lib/kernel/src/kernel.erl:155`). It does not exist
until the full OTP AC boot, including the `file_server_2` phase, completes.

---

## Dependency chain to file_server_2 B3

The dependency chain is linear; each layer blocks the next.

### 1. B1 -- prim_file/prim_buffer on_load intercept [OPEN]

`prim_file:on_load/0` calls `erlang:load_nif/2`, which DREAM returns
`{error, {load, not_supported}}` for. The bare `ok = erlang:load_nif(...)`
match fails, the on_load process crashes, and `prim_file` is rolled back.
This cascades into `kernel_sup`'s `on_load` child crashing (because
`init:run_on_load_handlers/0` runs pending on_load handlers), which
collapses `kernel_sup` via `one_for_all` with `intensity => 0`.

Fix: short-circuit `prim_file:on_load/0` and `prim_buffer:on_load/0` in
the scheduler's `run_on_load_for_module` before spawning the on_load
process (DREAM's native BIFs supersede the NIF surface; the Erlang
on_load body is redundant and cannot succeed).

Implementation site: `dreamvm-sched::lib` (`run_on_load_for_module`).
Estimated: 1 commit, ~1 day. Details in `file-server-2-investigation.md`.

### 2. B2 -- file_server_2 registered under kernel_safe_sup [OPEN]

After B1 lands, the kernel_sup on_load child completes cleanly, the
supervisor's `one_for_all` stabilises, and `file_server_2` starts.
`kernel_safe_sup` becomes registered as a side-effect of `kernel_sup`
startup (it is a sibling child in `kernel:init/1`).

Once `kernel_safe_sup` is registered, `dets_server:ensure_started/0`
can start its children successfully.

Implementation site: probe (`phase3_otp_ac_kernelprocess_boot.rs`) +
possible `init:run_on_load_handlers/0` stub in
`dreamvm-interp::dispatch_init_bif`.
Estimated: 1-2 days after B1. Details in `file-server-2-investigation.md`.

### 3. B3 -- file_io_server Pid-based IoDevice [OPEN, not on dets path]

B3 is **not on the dets critical path**. dets opens files with the `raw`
flag (`[raw, binary, read, write]` -- OTP source: `dets.erl:3374`):

```erlang
open_args(Access, RamFile) ->
    A1 = case Access of read -> []; read_write -> [write] end,
    A2 = case RamFile of true -> [ram]; false -> [raw] end,
    A1 ++ A2 ++ [binary, read].
```

`raw` mode goes through `prim_file:*` BIFs directly, bypassing
`file_server_2` and `file_io_server` entirely. DREAM has the `prim_file:*`
BIFs wired in `dreamvm-bif-file`. So once `kernel_safe_sup` is up (B1+B2),
dets file I/O should work through the existing native BIF path.

B3 (file_io_server Pid-based IoDevice) blocks `:io.format(Fd, ...)`,
`:disk_log`, and anything that sends `io_request` messages to a Pid device.
dets is not in that set.

---

## NIF absence (not a blocker for dets)

dets does not use any NIFs directly. Its file I/O goes through `file:open`
with `raw` mode (prim_file BIFs, wired in DREAM). `dets_v9.erl` uses only
standard Erlang operations. No NIF surface to worry about here.

---

## Blockers summary

| # | Blocker | Status | Notes |
|---|---------|--------|-------|
| B1 | `prim_file`+`prim_buffer` on_load intercept | OPEN | Short-circuit in sched run_on_load_for_module |
| B2 | `file_server_2` + `kernel_safe_sup` registered | OPEN | Blocked on B1 |
| B3 | `file_io_server` Pid-based IoDevice | OPEN | **NOT on dets path** |

dets unblocks after B1+B2. B3 is not required.

After B1+B2 land, re-run:

```
cargo test -p dreamvm --test dets_probe dets_open_insert_lookup_close -- --ignored
```

The expected next failure would be inside `dets:internal_open/3` if any
`prim_file:*` BIF is not handling the mode flags correctly (unlikely -- the
BIFs are wired -- but worth capturing if it surfaces).
