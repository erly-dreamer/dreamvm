# rebar3 cliff #4 investigation (2026-06-07)

<!-- STATUS: RESOLVED -->
<!-- All three cliff-#4 sub-items (beam_lib:chunks/2, .app write+consult,
     DAG term_to_binary compressed) were confirmed green in the original probe
     session. Commit "docs(rebar3): cliff-4 investigation -- beam_lib:chunks,
     .app write/consult, DAG term_to_binary all green" records this.
     The probe rebar3_cliff4_post_compile passes on the regular gate. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

All cliff-#4 items are green. The `rebar3_cliff4_post_compile` probe in
`crates/dreamvm/tests/rebar3_cliff4_probe.rs` passes on the regular gate.
Cliff 5 (`use_stdio` in `open_port`) and beyond are tracked in the backlog
and in `docs/process/rebar3-empirical-investigation.md`.

---

## Scope

Cliff #3 (`compile:file/2`) closed 2026-06-06. This investigation maps the
next set of operations rebar3 executes after a source file is compiled, as
part of the `rebar3 compile` flow.

## What rebar3 does after compile:file/2

The full `rebar3 compile` path (from `rebar_prv_compile.erl`):

1. `rebar_compiler_dag:init` -- loads DAG from disk via `file:read_file/1`
   + `binary_to_term/1`. Both are Rust BIFs in DREAM. Green.

2. `rebar_compiler_erl:compile_and_track/4` -> `compile:file/2` -- green
   (cliff #3).

3. `rebar_compiler_erl:compile_info/1` (line 298) -- after each compile,
   rebar3 calls `beam_lib:chunks(Target, [compile_info])` to extract the
   compiler version from the just-written `.beam` file. This drives
   `beam_lib:open_file/1` -> `file:open(F, [read, raw, binary])` ->
   `prim_file:read(Fd, 1 bsl 18)` loop -> `prim_file:close/1`.

4. `rebar_otp_app:preprocess/3` (line 142) -- writes the `.app` file from
   `.app.src`, then `validate_app/2` reads it back via `file:consult/1`.
   `file:write_file/2` (via `prim_file:write_file/2`) and `file:consult/1`
   (Rust BIF intercept) handle this.

5. `rebar_compiler_dag:maybe_store/5` -> `store_dag/3` (line 418) --
   serializes the DAG to disk: `term_to_binary(Record, [{compressed, 2}])`
   + `file:write_file/2`.

## Probe results

All three targeted steps are green on DREAM as of 2026-06-07.

### Step 1: `beam_lib:chunks/2`

`beam_lib:chunks(BeamFile, [compile_info])` returns `{ok, {Mod, Chunks}}`
on a real `.beam` file. The path:

- `beam_lib:open_file/1` (`beam_lib.erl:1296`):
  `file:open(FileName, [read, raw, binary])` -> `prim_file` fd (no `file_server_2`)
- `file:read/2` (`file.erl:1625`):
  `#file_descriptor{module=Module} -> Module:read(Handle, Sz)` -> `prim_file:read/2`

Both `prim_file:open/2` (raw mode accepted as inert per `handles.rs:34`) and
`prim_file:read/2` (`read_pos.rs`) are Rust BIFs. GREEN.

### Step 2: `.app` file write + consult round-trip

`file:write_file(AppFile, Spec)` writes the formatted `.app` term to disk.
`file:consult(AppFile)` reads it back. Both are Rust BIF intercepts.
The `{application, myapp, [...]}` term round-trips correctly. GREEN.

### Step 3: `term_to_binary/2` with `{compressed, 2}`

The DAG serialization uses `term_to_binary(Record, [{compressed, 2}])`.
DREAM's `term_to_binary/2` (`dreamvm-bif-erlang/src/term_to_binary.rs`)
handles the `{compressed, N}` option using zlib deflate. The round-trip
through `binary_to_term/1` produces the original term. GREEN.

## Cliff map

All previously-identified cliff-#4 sub-blockers are green:

| Step | BIF path | Status |
| ---- | -------- | ------ |
| `beam_lib:chunks/2` | `prim_file:open/2` + `prim_file:read/2` + `prim_file:close/1` | GREEN |
| `.app` write | `prim_file:write_file/2` | GREEN |
| `.app` consult | `file:consult/1` Rust intercept | GREEN |
| DAG serialization | `erlang:term_to_binary/2` `{compressed, N}` | GREEN |

## Historical next cliffs for `rebar3 compile`

Follow-up 2026-06-15: `rebar3 compile` on a generated `mylib` now verifies
dependencies, analyzes applications, compiles `mylib`, and exits 0. The
cliffs below are the historical blocker map that led to the current green
state.

### Cliff 5: `open_port` with `use_stdio` option

`rebar_utils:sh/2` calls:

```erlang
open_port({spawn, Cmd}, [exit_status, {line, 16384}, use_stdio,
                          stderr_to_stdout, hide, eof, binary])
```

DREAM's port option parser (`dreamvm-port/src/ops.rs`) does not recognise
`use_stdio` and raises `badarg`. This blocks every `rebar_utils:sh/2` call,
which is the execution substrate for git-dep version detection, system
checks, and any post-compile hooks that shell out.

Fix: add `use_stdio` and `nouse_stdio` as no-op atoms to `parse_one_port_opt`
in `dreamvm-port/src/ops.rs`. Trivial -- 2 lines.

OTP: `open_port` option list parsing, `use_stdio` is the default on Unix;
the atom is accepted but changes nothing (`erts/emulator/drivers/common_driver.c`).

### Cliff 6: `inets`/`httpc` application boot (online dep fetch)

`rebar3:start_and_load_apps/1` starts `inets` and calls
`inets:start(httpc, [{profile, rebar}])` unless `REBAR_OFFLINE=1`.
`inets` has a supervisor tree that has not been verified in DREAM.
Mitigation: use `REBAR_OFFLINE=1` to bypass this cliff for local testing.

### Cliff 7: rebar3 state init (`init_config/0`)

`rebar3:init_config/0` reads the global rebar config via
`rebar_config:consult_file/1` which calls `file:consult/1` (already green)
and constructs initial state. If `~/.config/rebar3/rebar.config` is absent
or `REBAR_GLOBAL_CONFIG_DIR` is not set, rebar3 defaults gracefully.
This is likely green but unverified.

### Cliff 8: `escript:script_name/0`

`rebar3:init_config/0` calls `escript:script_name/0` to get the rebar3 path.
`escript.beam` auto-loads; `script_name/0` is a pure OTP function backed by
`init:get_argument/1`. DREAM intercepts `init` args. Likely green but unverified.

## Summary

Cliff #4 is **fully cleared**. The `beam_lib:chunks/2` raw-file-read path,
the `.app` write+consult cycle, and `term_to_binary/2` compressed serialization
all work correctly on DREAM. The next actionable cliff is `use_stdio` in
`open_port` (2-line fix, trivial) followed by the `inets`/`httpc` application
boot path.

## Probe

`crates/dreamvm/tests/rebar3_cliff4_probe.rs` -- green, exercises all three
steps in a single test function (`rebar3_cliff4_post_compile`). Does not
require kernel boot (all BIFs in the probe are Rust-intercepted or pure
Erlang).
