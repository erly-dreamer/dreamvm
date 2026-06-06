# rebar3 empirical investigation

Static analysis of the rebar3 / hex build flow against DREAM v0.5
coverage. Goal: surface every BIF cliff a real rebar3 user would hit.

Sources: rebar3 source at `~/github/erlang/rebar3` (commit on disk),
OTP source at `~/github/erlang/otp`, DREAM compat matrix and stdlib
coverage sweep. No live rebar3 run attempted.

---

## Startup path (common to all commands)

rebar3 is an OTP escript. Startup sequence:

1. `rebar3:main/0` -> `init:get_plain_arguments/0` -- wired (DREAM
   intercepts init; returns `get_plain_arguments` from `InitArgs`).
2. `start_and_load_apps/1`:
   - `application:load/1` (rebar app) -- **blocked**. `application.beam`
     auto-loads fine; the application controller IS running (ADR 0012
     / v0.5 acceptance). `application:load/1` and `:start/1` route
     through it correctly. This unblocks.
   - `application:start(crypto)`, `start(asn1)`, `start(public_key)` --
     auto-loaded; these OTP apps boot via the AC. Likely works.
   - `application:start(ssl)`, `start(inets)` -- both are complex OTP
     apps with supervisor trees. ssl works (v0.5 acceptance). inets has
     NOT been verified in DREAM; it is not in the stdlib sweep.
   - `inets:start(httpc, [{profile, rebar}])` -- starts an httpc profile.
     httpc is a gen_server pool; auto-loads; **untested**. Skip with
     `REBAR_OFFLINE=1` to sidestep this cliff.
3. `init_config/0`:
   - `filelib:is_regular/1` -- auto-load; works.
   - `filename:absname/1` -- auto-load; works.
   - `escript:script_name/0` -- `escript.beam` auto-loads. **Untested**;
     depends on the escript BIF surface being present.
   - `dict:new/0` -- auto-load; works.
   - `file:consult/1` (for `rebar.config`) -- **first hard blocker**.
     `file:consult` calls `file:open` then `io:read(Fd, ...)`. In DREAM,
     `file:open` returns a `prim_file` `#file_descriptor{}`, not a
     `file_io_server` Pid. `io:read` expects a Pid IoDevice implementing
     the `io_request` protocol. Without `file_io_server` (gated on Chain
     A `file_server_2`), `file:consult` hangs or fails. This blocks
     rebar3 reading `rebar.config` on every command.
4. `run_aux/2`:
   - `code:ensure_loaded(prim_tty)` -- DREAM stubs `prim_tty`, returns
     `{module, prim_tty}`; io:setopts not called. OK.
   - `os:getenv/1,2`, `os:putenv/2` -- wired; works.
   - `code:get_path/0` -- wired; works.
   - `erlang:system_info(version)`, `system_info(otp_release)` -- wired.

**Startup verdict: blocked at `file:consult/1` for `rebar.config`.**

---

## Per-command analysis

### `rebar3 new app foo`

**Status: blocked (same file:consult gate).**

Needs `rebar.config` consult before the `new` provider runs. If that
were bypassed (e.g., no rebar.config in CWD), the `new` flow:

- `rebar_templater:new/4` -- reads template files, renders via
  `bbmustache:render/2` (pure Erlang; auto-loads), writes via
  `file:write_file/2` (wired in DREAM).
- `filelib:ensure_dir/1` (auto-load) + `file:write_file/2` (wired) --
  both work.

First cliff beyond the config read: none specific to `new`. The command
is otherwise simple file-write operations all covered in DREAM.

**Fix order:** file:consult (file_server_2 / file_io_server) unblocks.

---

### `rebar3 compile`

**Status: blocked (two independent cliffs).**

Cliff 1 -- `file:consult/1` (rebar.config): same as startup.

Cliff 2 -- `rebar_utils:sh/2` (port spawn for every compiler invocation
and git dep lock): `rebar_utils:sh` calls

```erlang
open_port({spawn, Cmd}, [exit_status, {line, 16384}, use_stdio,
                          stderr_to_stdout, hide, eof, binary])
```

DREAM's port option parser raises `badarg` on unrecognised atoms.
`use_stdio` is not in the recognised set (only `binary`, `eof`,
`exit_status`, `stderr_to_stdout`, `hide`, `{line, N}`, `{cd, Dir}`,
`{env, E}`, `{args, L}` are parsed). First call to `rebar_utils:sh`
raises `error:badarg`.

Fix: add `use_stdio` and `nouse_stdio` to the recognised option set in
`dreamvm-port/src/ops.rs` (no-ops on Unix, already the correct
semantics).

Cliff 3 (unblocks after 1 and 2) -- `compile:file/2`: the OTP compiler
`compile.erl` spawns a monitor process and reads output via
`spawn_monitor + receive`. Four blockers documented in
`tests/compile_forms_probe.rs`:

- `Repr::BitString` not implemented (`beam_asm.erl` uses bs ops to
  assemble BEAM chunks).
- HAMT map gaps (`maps:merge/2` partial, `maps:filter/2` missing,
  `maps:fold/3` apply_fun gap) in SSA passes.
- `spawn_monitor` DOWN-message delivery into the blocking receive in
  `do_compile/2`.
- ~57 compiler module auto-load chain; any opcode gap in any module
  surfaces as `UnsupportedInstruction`.

Cliff 4 -- `beam_lib:chunks/2` (streaming read): used by the compiler
DAG to check already-compiled `.beam` files. Requires the streaming
file-read path (file_io_server).

**Fix order (compile):**
1. `use_stdio` port option (trivial -- 2-line add).
2. `file:consult` / `file_io_server` (Chain A `file_server_2`).
3. `Repr::BitString` + HAMT map gaps + compiler module chain (large,
   tracked in backlog as `compile:forms/2 auto-load chain`).

---

### `rebar3 shell`

**Status: blocked (file:consult + io server stack).**

After the config-read cliff, `setup_shell/1` calls:

```erlang
case erlang:function_exported(shell, start_interactive, 0) of
    true  -> ok = start_interactive(ShellArgs);
    false -> ...user_drv setup...
end
```

On OTP 26+ `shell:start_interactive/0` exists. DREAM's `shell.beam`
auto-loads. `shell:start_interactive/0` starts the `user_drv` + `group`
process tree. This is the active `Now` item in `docs/process/plan.md`
(user_drv + group + io_server stack). Phase A (dreamvm_user_io as user)
landed; Phases B-D (sync io_request, `io:get_line`, remsh) remain.

Without a working io_server, `rebar3 shell` starts but drops to a
non-interactive prompt -- no REPL input is processed.

`maybe_boot_apps/1` calls `application:ensure_all_started/1` -- works
(v0.5 acceptance).

`maybe_run_eval/1` uses `erl_scan:string/1` + `erl_parse:parse_exprs/1`
+ `erl_eval:exprs/2` -- all pure Erlang; auto-load works if no opcode
gaps in those modules (likely fine).

**Fix order (shell):**
1. `file:consult` (rebar.config read).
2. io_server Phase B-D (plan Now item).

---

### `rebar3 eunit`

**Status: blocked (compile + eunit + cover chain).**

After compile (see above), `rebar_prv_eunit` calls `eunit:test/2`.
`eunit.beam` auto-loads. eunit's core deps: `beam_lib`, `erl_parse`,
`erl_scan`, `dict`, `sets`, `gb_trees`, `timer`, `re`, `string` --
all auto-loadable.

`eunit` itself works if the test `.beam` files were compiled
externally. If `rebar3 compile` is blocked, eunit never gets compiled
test modules.

Cover integration (`rebar_prv_cover:maybe_cover_compile/1`) calls
`cover:compile_beam/1`. `cover.erl` (OTP tools) auto-loads; its
form-patch path calls `compile:forms/2` (blocked). `cover.erl` checks
`code:coverage_support/0` first; DREAM stubs this returning `false`, so
`cover.erl` falls back to form-patch using `compile:forms/2`. Blocked.

**Fix order (eunit):** compile chain must green first.

---

### `rebar3 ct`

**Status: blocked (compile + common_test application boot).**

`ct:run_test/1` requires the `common_test` OTP application to be
started. `common_test` boots a supervisor tree involving `ct_logs`,
`ct_hooks`, `test_server_ctrl`. These auto-load but depend on:

- `file:consult` / `file_io_server` for CT config files.
- `os:cmd/1` (not wired -- uses `open_port({spawn, ...})` which
  bypasses the `use_stdio` badarg only if DREAM's port parse is fixed).
  CT uses `os:cmd` for `ct_run` subprocess checks.
- `io:format(Fd, ...)` to a file IoDevice (CT log files) -- requires
  file_io_server.

**Fix order (ct):** same compile chain + file_io_server + os:cmd.

---

### `rebar3 release`

**Status: blocked (compile chain + relx).**

After compile, `rebar_relx:do/2` calls `rlx_config:to_state/1` and
`relx:build_release/2`. relx is pure Erlang; it reads release config
via `file:consult`, assembles a release directory, and copies `.beam`
files.

`zip:create/2,3` is used to bundle the release escript archive. DREAM's
`zip.beam` auto-loads but compressed archives fail (zlib gap noted in
stdlib sweep). Store-mode (uncompressed) zip works.

`code:root_dir/0` is called by relx to find the OTP lib dir -- wired in
DREAM.

**Fix order (release):** file:consult first; then compile chain. zip
compressed mode (zlib gaps) is a secondary cliff.

---

## Cliff summary and fix order

| Priority | Cliff | Commands blocked | Fix size |
| -------- | ----- | ---------------- | -------- |
| 1 | `open_port` `use_stdio` option: `badarg` | compile, shell (dep fetch) | Trivial (2 lines in dreamvm-port/ops.rs) |
| 2 | `file:consult` / `file_io_server` (Chain A `file_server_2`) | all | Large (plan Up Next #2) |
| 3 | `compile:file/2` + `compile:forms/2` chain (Repr::BitString, HAMT, 57-module auto-load) | compile, eunit, ct, release | Substantial (backlog: compile:forms/2 chain) |
| 4 | `cover:compile_beam/1` via `compile:forms/2` | eunit --cover, ct | Blocked on #3 |
| 5 | io_server Phases B-D (`io:get_line`, interactive REPL) | shell | Plan Now item |
| 6 | inets/httpc application boot (dep fetching in online mode) | compile --deps | Unknown; use `REBAR_OFFLINE=1` to skip |
| 7 | `zip:create` compressed mode (zlib gap: `safeInflate`, deflate dict) | release | Medium (backlog BL-STDLIB-12) |

---

## OTP modules rebar3 uses (cross-referenced against DREAM)

| Module | DREAM status | rebar3 consumer | Cliff? |
| ------ | ------------ | --------------- | ------ |
| `application` | faithful (v0.5 AC) | startup, shell, eunit | No |
| `beam_lib` | auto-load | compile DAG, cover | Gated on file_io_server |
| `binary` | faithful | widespread | No |
| `calendar` | auto-load | n/a direct | No |
| `code` | partial/faithful for load path | all | No (root_dir wired) |
| `compile` | blocked (4 sub-blockers) | rebar3 compile | **Yes (#3)** |
| `cover` | auto-load; form-patch blocked | eunit --cover | **Yes (#3)** |
| `crypto` | partial/faithful | startup | No |
| `ct` | auto-load; full boot unverified | rebar3 ct | **Untested** |
| `dict` | auto-load | state cache | No |
| `digraph` / `digraph_utils` | auto-load | compile DAG | No |
| `epp` | auto-load | compile dep scan | Likely OK |
| `erl_anno` | auto-load | compiler | No |
| `erl_eval` | auto-load | --eval, config scripts | No |
| `erl_parse` | auto-load | config, eunit | No |
| `erl_scan` | auto-load | config, eunit | No |
| `erl_syntax` / `erl_syntax_lib` | auto-load | compile dep scan | No |
| `erlang` | partial/faithful | everywhere | exit/2 gap (BL-STDLIB-01) |
| `escript` | auto-load; NIF surface untested | startup | **Untested** |
| `ets` | faithful via erts_internal | rebar state | No |
| `eunit` | auto-load | rebar3 eunit | Gated on compile chain |
| `file` | partial | all (rebar.config) | **Yes (#2, file:consult)** |
| `filelib` | auto-load | all | No |
| `filename` | auto-load | all | No |
| `gen_event` | auto-load | error_logger | No |
| `gen_server` | auto-load | all | No |
| `httpc` / `inets` | unverified | dep fetch | **Untested (#6)** |
| `inet` | partial | network ops | No (gen_tcp works) |
| `init` | stubbed/partial | startup | No (get_plain_arguments wired) |
| `io` | partial | logging, shell | **Yes for io:read (#2,#5)** |
| `io_lib` | auto-load | formatting | No |
| `lists` | faithful | everywhere | No |
| `logger` | auto-load | rebar log | No |
| `maps` | faithful | everywhere | No |
| `net_kernel` | partial | dist checks | No (local use only) |
| `os` | partial | getenv, type | No (getenv wired; cmd not needed for basic ops) |
| `proplists` | auto-load | opts | No |
| `public_key` | partial | ssl startup | No (Phoenix path works) |
| `re` | partial | file scanning | re:replace gap (BL-STDLIB-06) |
| `sets` | auto-load | compiler | No |
| `shell` | auto-load | rebar3 shell | Gated on io_server |
| `ssl` | faithful (Phoenix path) | startup | No |
| `string` | auto-load | formatting | No |
| `supervisor` | auto-load | app trees | No |
| `timer` | auto-load | retries | No |
| `unicode` | partial | string ops | No |
| `uri_string` | auto-load | hex URLs | No |
| `user_drv` | partial (Phase A) | shell | **Yes (#5)** |
| `xref` | auto-load | rebar3 xref | file_io_server gated |
| `zip` | auto-load; compressed blocked | release | **Yes (#7)** |

---

## Backlog cross-references

- `use_stdio` port option: new item, not yet in backlog.
- `file_io_server` / Chain A `file_server_2`: plan Up Next #2.
- `compile:forms/2` chain: backlog "Tools / In-VM compiler".
- `code:coverage_support/0` + `cover` form-patch: backlog "Tools".
- io_server Phases B-D: plan Now item (user_drv + group + io_server).
- inets/httpc: untracked; suggest scoping pass before v0.6.
- `zip` compressed mode / `zlib:safeInflate`: BL-STDLIB-12.
- `re:replace/3,4`: BL-STDLIB-06.
- `erlang:exit/2`: BL-STDLIB-01.

---

## Recommended fix sequence (smallest first)

1. **`use_stdio` / `nouse_stdio` port option** -- add to the recognised
   set in `dreamvm-port/src/ops.rs::parse_one_port_opt`. No-op on Unix.
   Unblocks every `rebar_utils:sh/2` call, which is the execution
   substrate for all rebar3 shell-out operations.

2. **`file_io_server` + `file_server_2` (Chain A)** -- unblocks
   `file:consult`, `beam_lib:chunks`, `io:read(Fd)`, `:dets`, and
   the entire config-read path for every rebar3 command.

3. **`compile:file/2` chain** -- `Repr::BitString` first (unblocks
   `beam_asm`), then HAMT map gaps, then the 57-module auto-load chain.
   This is the largest work item.

4. **io_server Phases B-D** -- unblocks interactive `rebar3 shell`.

5. **inets/httpc scoping pass** -- verify the httpc supervisor tree
   boots under DREAM; needed for online dep fetching.
