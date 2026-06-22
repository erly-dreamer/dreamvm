# ct_run / common_test compat -- design + sequencing

> The compat-binary tree (`docs/design/compat-binary-tree.md`) classifies
> `ct_run` as **Class A** (an `erl` launcher around an OTP `.beam` module)
> and explicitly defers it to its own sub-design (CB-10). This doc is that
> sub-design -- the `ct_run`/`common_test` equivalent of the sibling
> `dialyzer-typer-compat.md` (CB-9). It maps how `ct_run` runs a
> `common_test` suite on a BEAM node (cited to OTP source), audits DREAM's
> substrate readiness against the *code* (not the backlog), decides the
> launcher, and sequences the work into gated chunks with a real
> differential.

The discipline anchors:

- **ADR 0012** -- DREAM consumes OTP's own `ct_run.beam` and the whole
  `common_test` OTP app (~80 modules, including the folded-in
  `test_server*` set). It does **not** reimplement common_test. The work
  is the launcher (a fixed `-s` flag prefix, the CB-1 `erlc`/CB-9
  pattern) plus closing the substrate deps the framework leans on.
- **BEAM-compat (non-negotiable)** -- ct_run's per-testcase pass/fail
  results, its `{Ok, Failed, {UserSkip, AutoSkip}}` summary, and its
  process exit code must match C BEAM's common_test on the same suite.
  The exit codes are a fixed contract: `?EXIT_STATUS_TEST_SUCCESSFUL` (0),
  `?EXIT_STATUS_TEST_CASE_FAILED` (1), `?EXIT_STATUS_TEST_RUN_FAILED` (2)
  returned via `halt(ExitStatus, [{flush,false}])` (`ct_run.erl:46-48`,
  `:225`). The differential oracle (ADR 0008) is the discipline; do not
  work around a failing oracle by changing it.
- **No fabrication** -- every run-model and exit-code claim below is cited
  to `~/github/erlang/otp/` at the pinned OTP 29.0.1 (`mise.toml`); the
  install probed at `$ROOT = .../erlang/29.0.1`.
- **simplicity.md** -- reuse the CB-1 launcher seam; do not add a second
  binary or a parallel launcher path.

## 1. How ct_run runs a common_test suite on a BEAM node

### 1a. The C launcher (Class A, `erl` + `-s`)

`ct_run` is a tiny C front-end (`erts/etc/common/ct_run.c`) that assembles
an `erl` argv and `exec`s it (`run_erlang` -> `execvp`,
`ct_run.c:319,426`). Unlike erlc/dialyzer/typer, it dispatches via **`-s`
(not `-run`)** and it does *not* push `-boot no_dot_erlang`. The argv it
builds for the default (NORMAL_MODE) path, verified against the source:

```
erl -sname ct -s ct_run script_start -s erlang halt <translated user flags>
```

- **`-sname ct`** (default) or **`-name <n>`** if `-name` was given
  (`ct_run.c:196-197,256-261`). ct_run *always* boots a distributed node
  (short name `ct` by default) -- distribution is on even for a local
  single-suite run.
- **`-s ct_run script_start`** -- the entry (`ct_run.c:276`). With no
  trailing args this is `apply(ct_run, script_start, [])`, i.e.
  `ct_run:script_start/0`.
- **`-s erlang halt`** appended in NORMAL_MODE (`ct_run.c:277`) as the
  belt-and-suspenders terminator (script_start also halts itself, below).
- The mode flags select the prefix: `-vts` -> VTS_MODE (adds
  `ct_webtool`), `-shell` -> CT_SHELL_MODE (no trailing `erlang halt`),
  `-ctmaster` -> MASTER_MODE, `-ctname` -> ERL_SHELL_MODE
  (`ct_run.c:222-244,267-278`). NORMAL_MODE is the MVP target.

**The flag-rename pass** (`ct_run.c:281-302`) is load-bearing for the
launcher: ct_run renames three user flags so they reach `init` without
colliding with `erl`'s own flags, then passes everything else through
verbatim:

| User flag | Pushed to erl as | Evidence |
|-----------|------------------|----------|
| `-erl_args` | `-ct_erl_args` (a marker; everything after stays raw) | `ct_run.c:282-283` |
| `-config <f>` | `-ct_config <f>` | `ct_run.c:289-290` |
| `-decrypt_key` | `-ct_decrypt_key` | `ct_run.c:291-292` |
| `-decrypt_file` | `-ct_decrypt_file` | `ct_run.c:293-294` |
| `-sname`/`-name` | consumed (already turned into the node flag) | `ct_run.c:285-287` |
| everything else (`-dir`, `-suite`, `-group`, `-case`, `-logdir`, `-pa`, ...) | passed through unchanged | `ct_run.c:295-300` |

Crucially, the CT control flags (`-dir`, `-suite`, `-logdir`, `-pa`,
`-ct_config`, ...) are passed as **ordinary `erl` flags**, NOT after
`-extra`. They therefore land in `init:get_arguments/0`, which is exactly
where `script_start/0` reads them (below). The `-erl_args` marker is the
split point: anything after it is meant for the emulator, not CT.

### 1b. The entry point (cited)

`ct_run:script_start/0` (`ct_run.erl:83-125`):

1. `process_flag(trap_exit, true)`.
2. `Init = init:get_arguments()` -- reads the **whole** init flag set.
3. `CtArgs = takewhile(/= ct_erl_args, Init)` -- everything before the
   `-ct_erl_args` marker is CT's; the rest is the emulator's.
4. `rel_to_abs(CtArgs)` -- canonicalises `-pa`/`-pz` to absolute paths
   *before* CT changes CWD to the logdir (so app modules stay findable).
5. Merges with `application:get_env(common_test, run_test_start_opts)`
   (the `ct:run_test/1` programmatic path; empty for the CLI).
6. `--help` -> `script_usage()`; else `script_start(Args)`.

`script_start/1` (`ct_run.erl:127-170`) prints the banner, then
`spawn_link`s `script_start1/2` (the actual runner) and blocks in a
`receive` for either an `{'EXIT',Pid,Reason}` (crash -> RUN_FAILED) or
`{Pid, Result}`. It maps the result via `analyze_test_result/2`
(`:172-208`) -> an exit status, then `finish/3` (`:210-229`) calls
`halt(ExitStatus, [{flush,false}])`.

**The exit-status contract** (`ct_run.erl:46-48,177-194`):

- `{Ok, Failed, {UserSkip, AutoSkip}}` with `Failed == 0` and
  `AutoSkip == 0` -> `0` (`EXIT_STATUS_TEST_SUCCESSFUL`).
- `Failed > 0` -> `1` (`EXIT_STATUS_TEST_CASE_FAILED`).
- `AutoSkip > 0` -> `1` unless `-exit_status ignore_config` (then `0`).
- A crash / `{error,_}` -> `2` (`EXIT_STATUS_TEST_RUN_FAILED`).

This `{Ok, Failed, {UserSkip, AutoSkip}}` tuple + exit code is the
differential surface; it must match C BEAM byte-for-byte.

### 1c. The modules it loads (auto-load via the `$ROOT/lib/*/ebin` glob)

The `common_test` OTP app ships ~80 pure-Erlang modules in
`$ROOT/lib/common_test-<vsn>/ebin` (probed: `common_test-1.31`). OTP 29
**folds the old `test_server` app into `common_test`** -- there is no
standalone `test_server-<vsn>` dir; `test_server.beam`,
`test_server_ctrl.beam`, `test_server_io.beam`, `test_server_gl.beam`,
`test_server_node.beam`, `test_server_sup.beam` all live under
`common_test-1.31/ebin` (probed). `common_test.app` lists only
`{applications,[kernel,stdlib]}` (probed) -- no heavyweight runtime-app
dependency to start.

All are pure Erlang and auto-load on DREAM's interpreter; there is no
native code to port. They land on the code path automatically because
DREAM's `discover_otp_lib_ebins` globs every `$ROOT/lib/*/ebin`
(`daemon_cmd.rs:1973,2024-2042`), which includes `common_test/ebin`,
`compiler/ebin`, `xmerl/ebin` (CT include path), `parsetools/ebin`,
`syntax_tools/ebin`. The work is therefore **not** "load these modules";
it is "the BIFs and stdlib helpers those modules call must behave like C
BEAM's", plus the launcher.

### 1d. How a suite is discovered, compiled, run, and logged

The weight is in `script_start1/2` -> `do_run/4` (`ct_run.erl:231,1685`).
The substrate-relevant phases:

1. **Flag -> app-env translation** (`ct_run.erl:267-415`): CT reads its
   flags out of `Args` (the `init:get_arguments/0` slice) and stuffs them
   into `application:set_env(common_test, ...)` (`auto_compile`,
   `include`, `basic_html`, `decrypt`, ...). Heavy use of
   `application:set_env/3` + `proplists`.
2. **Suite discovery + runtime compilation** (`auto_compile` default
   **true**, `ct_run.erl:284-309`). For each test dir/suite, CT calls
   `run_make/5` (`ct_run.erl:2660-2720+`), which `file:set_cwd`s into the
   test dir, builds `ErlFlags = UserInclude ++ [{i,CtInclude},
   {i,XmerlInclude}, debug_info | COpts]`, and runs `ct_make:all/files`.
   `ct_make:do_recompile/4` (`ct_make.erl:288-296`) is the load-bearing
   line:
   ```erlang
   compile:file(File, [report_errors, report_warnings | Opts])
   ```
   then `maybe_load/3` -> `code:load_abs(filename:join(Dir,Mod), Mod)`
   (`ct_make.erl:298-318`). **So common_test runs the OTP compiler at
   runtime to turn `_SUITE.erl` into a loaded `_SUITE.beam`** -- the same
   compiler-app prerequisite typer's source mode hits (DT-5 / GAP-2 in the
   dialyzer sub-design). `no_auto_compile` skips this and consumes
   prebuilt `.beam` suites (the MVP escape hatch, below).
3. **Testcase execution** via `test_server_ctrl` (folded into
   common_test). Each suite's `all/0` is called; `init_per_suite`,
   `init_per_testcase`, the testcases, and the `end_per_*` callbacks run
   as supervised processes. Testcase io is captured through a dedicated
   **group leader** (`test_server_gl`) and `test_server_io`. ETS holds the
   run state; `timer` paces (`ct_run.erl` uses `timer:sleep`, `:212`).
4. **Log + HTML output**: CT creates a timestamped `ct_run.<node>.<ts>`
   logdir (default under CWD or `-logdir`), writes per-suite/per-case HTML
   + the top-level `index.html`/`all_runs.html` via `ct_logs`. This is
   `file:make_dir` + `file:write_file` + `filelib` dir traversal at
   volume.

### 1e. The heavy substrate deps (the real surface)

Distilled from the run model, the deps that actually carry weight:

1. **`compile:file/2`** (the OTP compiler app) -- hard-required whenever
   `auto_compile` is on (the default): every `_SUITE.erl` is compiled at
   runtime, with `debug_info`, then `code:load_abs`'d. Large pure-Erlang
   surface; **the shared prerequisite with typer (DT-5) and dialyzer's
   debug_info backend (DT-2/GAP-2)**. The MVP sidesteps it with
   `-no_auto_compile` + a prebuilt suite `.beam`.
2. **`file` / `filelib`** -- `file:set_cwd/1`, `file:get_cwd/0`,
   `file:make_dir/1`, `file:write_file/2`, `file:read_file_info/1`,
   `filelib:wildcard/1`, `filelib:fold_files/5` for suite discovery + log
   dir traversal + HTML output.
3. **`code:load_abs/2`** -- loads the just-compiled (or prebuilt) suite
   `.beam` into the running node.
4. **`application:set_env/get_env`** -- CT's flag-state plumbing; the
   `application` controller is a pure-Erlang OTP app that runs on the
   kernel boot DREAM already performs.
5. **ETS** -- `test_server_ctrl` + `ct_util` keep run state in ETS
   (`ets:new/insert/lookup/delete`, match-specs for some lookups).
6. **process fan-out + group leaders + `trap_exit`** -- the runner
   `spawn_link`s, the testcase io is redirected through a per-run group
   leader (`test_server_gl`), and `script_start/1` blocks on `'EXIT'`
   delivery. Group-leader inheritance and `'EXIT'` ordering must be exact.
7. **`timer`** -- `timer:sleep` pacing (pure stdlib; probed present).
8. **`os:cmd` / `open_port`** -- some hooks/test utilities shell out;
   `os:cmd` uses a `{spawn, Cmd}` port. Not on the core run path but
   common in real suites.
9. **distribution** -- ct_run *always* boots distributed (`-sname ct`).
   For a local single-suite run this is a self-node only; `ct_peer`/
   `ct_slave` (multi-node CT) and `ct_master` add real cross-node dist
   and are explicitly deferred.

## 2. DREAM readiness audit (verified against code)

Per the brief's warning that backlog/investigation items are often
already done, every row below is cited to actual crate source or a probe,
not to a backlog claim.

| Dep | Verified-in-code state | Evidence |
|-----|------------------------|----------|
| `-s M F` (multi-entry) + halt exit-code propagation | **WIRED** | `daemon_cmd.rs:2428-2452` (`-s`/`-run` -> `Apply`), `:2470-2485` (`HaltRequested` -> OS exit code). `-s ct_run script_start` -> arity-0 `ct_run:script_start()` per `s_flag_to_mfa` (`:2509-2548`, two-token -> empty args). |
| CT flags reach `init:get_arguments/0` | **WIRED by construction** | `configure_init_args` (`daemon_cmd.rs:2139-2252`) routes every non-`-extra` flag into `pairs` -> `InitArgs::from_pairs`, exposed via `init:get_argument/1`. `-dir`/`-suite`/`-ct_config` are ordinary flags (not after `-extra`), so they land here -- exactly where `script_start/0` reads them. |
| OTP app discovery onto code path | **WIRED** | `daemon_cmd.rs:1973,2024-2042` globs `$ROOT/lib/*/ebin` (picks up common_test/compiler/xmerl/parsetools/syntax_tools). Probed: `common_test-1.31/ebin/ct_run.beam`, `ct_make.beam`, `test_server*.beam` all present. |
| `file:set_cwd/1`, `get_cwd/0`, `make_dir/1`, `list_dir/1`, `read_file_info`, `write_file` | **WIRED** | `dreamvm-bif-file/src/dispatch.rs:107-155` (`get_cwd`/`set_cwd`/`make_dir`/`list_dir`/`read_file_info` prim_file shims); `lib.rs:33-37` enumerates the full prim_file verb set. |
| `filelib:wildcard` / `fold_files` | **READY (pure Erlang)** | `filelib` is pure stdlib built on `prim_file:list_dir` + `read_file_info` (both WIRED above); auto-loads. Unexercised on this path -- see GAP-2. |
| ETS (`new`/`insert`/`lookup`/`delete`/`tab2list`/match-spec) | **WIRED** | `dreamvm-ets/src/ets_bif_table.rs:21-28` (verb list), `:334` (`tab2list`), `:909` (`match_spec_compile`). |
| `application:set_env`/`get_env` | **READY** | `application` is a pure-Erlang OTP app on the kernel boot DREAM performs; the env table is ETS-backed (WIRED). |
| `timer` | **READY (pure stdlib)** | probed: `stdlib-8.0/ebin/timer.beam` present, auto-loads; `timer:sleep` is `receive after`. |
| `code:load_abs/2` | **WIRED** | the code server loads `.beam` by path; the daemon already loads OTP `.beam` from the lib glob. |
| `os:cmd` / `open_port({spawn,Cmd})` | **WIRED** | `dreamvm-port` supports `{spawn,Cmd}` + `{spawn_executable,Path}` (`port.rs:109-115`, `ops.rs:104,176`); `open_port/2` interp-delegated (`erts_internal.rs:2475-2519`). `os:cmd` uses `{spawn,Cmd}` (`os.erl:521`). |
| `spawn_link` / `trap_exit` / `'EXIT'` delivery | **WIRED** | process BIF set (`dreamvm-bif-erlang/src/process.rs`); the shell arc proved group-leader inheritance + plain-spawn GL (memory: shell phase3/4). |
| `compile:file/2` (suite compile) | **GAP (shared w/ typer/dialyzer)** | `compile` auto-loads (globbed) but the compiler-app surface is **not differentially proven through CT** -- see GAP-1. |

### Named gaps after re-verification (the actual cliff)

The launcher + init-arg + file/ETS substrate is **ready**; the cliff is
the same compiler-on-source surface the dialyzer/typer sub-design names,
plus two CT-specific unknowns that only a real run flushes.

- **GAP-1 (the real one, shared): `compile:file/2` on the suite-compile
  path.** With `auto_compile` on (the default), CT runs the OTP compiler
  at runtime on every `_SUITE.erl`. This is the **same compiler-app
  prerequisite as typer's source mode (DT-5) and dialyzer's debug_info ->
  Core backend (DT-2/GAP-2)**. It is loadable and pure Erlang, but it
  exercises a wide BIF/opcode surface DREAM has not differentially proven
  *through CT*. **MVP escape hatch:** `-no_auto_compile` + a *prebuilt*
  suite `.beam` (compiled on C BEAM, committed as a fixture) sidesteps it
  entirely -- the suite is then just `code:load_abs`'d. The MVP takes that
  path; the compiler-on-source path is DT-CT-4.
- **GAP-2 (latent): `filelib` dir traversal + log/HTML output at volume.**
  The prim_file verbs are WIRED, but CT's `ct_logs` writes a timestamped
  logdir tree (`file:make_dir` + many `file:write_file` + `filelib`
  globbing). Unproven *through CT*; a real run is the first exercise. Low
  risk (every primitive is WIRED) but the volume + the timestamped-dir
  naming are unexercised.
- **GAP-3 (latent): group-leader io capture (`test_server_gl` /
  `test_server_io`).** CT redirects each testcase's io through a dedicated
  group leader so per-case output is captured into the HTML log. DREAM's
  GL inheritance is proven for the REPL/plain-spawn case (memory: shell
  phase3/4 GL-inheritance fix), but CT's *explicit GL swap per testcase*
  is a distinct path. Needs a one-shot smoke that captured io reaches the
  log, not the console.
- **GAP-4 (deferred, large): distributed CT.** `ct_peer`/`ct_slave`
  (multi-node suites) and `ct_master` boot *additional* nodes over real
  dist. ct_run's default `-sname ct` self-node works on DREAM's existing
  dist surface, but spawning peer nodes is the heavy dist path -- deferred
  (DT-CT-6).

## 3. The launcher decision

**DECISION: native basename/subcommand dispatch reusing the CB-1 `erlc`
launcher seam -- one fixed flag-prefix assembler with the `ct_run.c`
flag-rename pass, no new binary, no new launcher path.**

- `ct_run` (basename or `dream ct_run`) assembles
  `-sname ct -s ct_run script_start -s erlang halt` and routes the
  translated user flags through the existing `run_as_erl` /
  `run_erl_shim_inner` machinery (the multi-`-s` -> `Apply` dispatch
  erlc/escript/dialyzer use). The two `-s` entries are handled in source
  order by the existing loop (`daemon_cmd.rs:2378-2456`).
- The launcher must replicate `ct_run.c`'s **flag-rename pass**
  (`ct_run.c:281-302`): `-config` -> `-ct_config`,
  `-decrypt_key`/`-decrypt_file` -> `-ct_*`, `-erl_args` -> the
  `-ct_erl_args` marker (and stop translating after it), `-sname`/`-name`
  consumed into the node flag. Everything else passes through. This is the
  one place ct_run differs materially from the erlc/dialyzer launchers and
  it is small + mechanical.
- `-name`/`-sname` from the user override the default `-sname ct`
  (`ct_run.c:211-220`); `-shell`/`-vts`/`-ctmaster`/`-ctname` select a
  different mode prefix -- **defer all non-NORMAL modes** to DT-CT-6.
- Add `"ct_run"` to `OTP_SHIM_NAMES` (`main.rs:38`) so the busybox-style
  basename dispatch routes it, per the compat-binary-tree CB-4 install
  model. Until install-layout lands, `dream ct_run ...` is the interim
  entry.
- **Note vs dialyzer/typer:** ct_run does **not** pass `-boot
  no_dot_erlang`, so it does **not** depend on the CB-0 named-boot
  resolver. It *does* require a **distributed boot** (`-sname ct`), which
  the dialyzer/typer path does not -- DREAM's dist is already up
  (v0.5 cluster work), so the self-node is free; only multi-node (GAP-4)
  is extra.

This is the simplest faithful surface (simplicity.md) and it inherits the
exit-code propagation (`halt(ExitStatus,...)` -> process exit) that the
`-noshell` halt path already wires (`daemon_cmd.rs:2470-2485`).
**Rejected:** a Rust ct_run front-end with its own `main` (buys nothing;
OTP's is a near-identical C stub); reimplementing any common_test /
test_server module (ADR 0012).

## 4. Sequenced chunks + gates

Priorities reflect that ct_run gates **test-suite CI**, not the build/run
loop -- it sits at P2 in the compat-binary tree (CB-10). The MVP is "run a
single trivial prebuilt `_SUITE.beam` (one pass + one fail) on DREAM and
match common_test's summary + exit code against OTP 29.0.1"; the expensive
parts (runtime suite compilation, distributed CT, the hook/cover surface)
defer behind it.

**Prereqs (not owned here):** the multi-`-s` halt path (done); OTP app
discovery glob (done); distributed self-node boot (done). ct_run needs no
CB-0 named-boot resolver (it passes no `-boot`).

**DT-CT-1 -- launcher + boot, no run (gate: process starts + halts).
[DONE 2026-06-14 -- launcher GREEN; empirical run surfaced B-DIST.]**
Implemented as a dedicated `dreamvm-cli` launcher (`ct_run_erl_flags`)
with basename dispatch + a `Command::CtRun` subcommand (NOT
`OTP_SHIM_NAMES` -- ct_run prepends a prefix + applies the rename pass,
so it is a dedicated launcher like erlc/escript/dialyzer, not a
pass-through shim). Assembles the `-sname ct -s ct_run script_start -s
erlang halt` prefix and the full `ct_run.c` flag-rename pass; routes
through `run_as_erl`. 9 unit tests cover default node + NORMAL_MODE
prefix, the `-config`/`-decrypt_*` renames, the `-erl_args` ->
`-ct_erl_args` marker (translation stops after it), user
`-name`/`-sname` override, the no-`-boot` invariant, and the empty-args
case. **The launcher fires correctly end-to-end** (both `ct_run`
basename and `dream ct_run`); the first downstream blocker is **B-DIST**
(`backlog.md` §10): `ct_run`'s mandatory `-sname ct` boots OTP's stock
`net_kernel`, which hits DREAM's `prim_inet:open` -> `{error,
eafnosupport}` stub and fails with `nodistribution` before CT starts.
That is a `dreamvm-bif-inet` / dist-boot-wiring gap, not a launcher gap.
(The `--help` / `script_usage/0` exit-code differential is moot until
B-DIST clears, since `script_start/0` runs only after the kernel app
boots distributed.)

**DT-CT-4: comprehensive discovery sweep -- broadest single-suite CT acceptance
(gate: summary + exit code + per-case names match OTP). [GREEN 2026-06-22.]**
`discovery_SUITE` (committed fixture, OTP 29.0.1) exercises the *full* CT
surface in one suite: `all/0` + `suite/0` + `groups/0`; `init/end_per_suite`,
`init/end_per_group`, `init/end_per_testcase`; a `require`'d config key
(`discovery_SUITE.cfg` -> `{discovery_key, discovery_val}`); `ct:pal` +
`ct:log`; `ct:comment`; `ct:fail` (counted Failed); `erlang:error` crash
(counted Failed); explicit `{skip, _}` return (counted UserSkip); a two-case
group (`grp_simple`, `grp_nested`) via `groups/0` and `{group, grp}` in
`all/0`; and a per-testcase timetrap override + the over-budget case
(`tc_timetrap_exceeds` -- B-CT-TSSPIN regression guard). Captured C BEAM oracle
(`ct:run_test/1` on the same `discovery_SUITE.beam`): `{5, 3, {1, 0}}` (5 ok,
3 failed, 1 user-skip, 0 auto-skip of 9 cases) -> exit 1. **DREAM matches
exactly** (verified live). The `timetrap_exceeds` case correctly reports
`=result failed: timeout, [{timer,sleep,...}]`, confirming the
`process_info` list-of-keys cross-process fix. Acceptance:
`ct_run_discovery_suite_matches_c_beam_oracle` in
`dreamvm-cli/tests/integration.rs`.

**DT-CT-3: deep-surface differential, one prebuilt suite, full per-case
surface (gate: summary + exit code + per-case results match OTP). [GREEN
2026-06-19.]** Building on DT-CT-2 (pass + fail only), `deep_SUITE`
(committed fixture, OTP 29.0.1) exercises the *full* per-case surface in
one run: a passing case, a crashing failure, a `ct:fail/1` failure, an
explicit `{skip, _}` return, `ct:comment/1`, `ct:get_config` (require-config
file `deep_SUITE.cfg`), `ct:pal`/`ct:log`, init/end suite-, group-, and
testcase-callbacks (asserted in-band so a wrong Config thread or callback
order fails the case), and a test group via `groups/0` + `{group, _}` in
`all/0`. Captured C BEAM oracle (`ct:run_test/1`): `{5, 2, {1, 0}}`
(5 ok, 2 failed, 1 user-skip of 8 cases) -> exit 1. **DREAM matches exactly**:
`TEST COMPLETE, 5 ok, 2 failed, 1 skipped of 8 test cases`, exit 1, and the
per-case `=case`/`=result` lines in suite.log are byte-identical to OTP
(verified live; acceptance `ct_run_deep_suite_matches_c_beam_oracle` in
`dreamvm-cli/tests/integration.rs`).

The companion `timetrap_SUITE` fixture (one in-budget case + one that exceeds
a 2s timetrap) exercises the B-CT-TSSPIN regression guard. The counted tally
matches OTP exactly (`{1, 1, {0, 0}}`, exit 1, ~6s wall -- the parked timetrap
wakes and fails the case, no busy-spin). The timetrap reason-term divergence
that existed at DT-CT-3 filing time -- DREAM reporting
`failed: {timetrap_timeout,2000,[]}` instead of OTP's `failed: timeout` -- is
**FIXED**: `try_process_info_cross_intercept` in `dreamvm-interp`
(`crates/dreamvm-interp/src/lib.rs`, see DT-CT-3 comment at the list-of-keys
arm) now handles `process_info(Pid, [current_stacktrace, dictionary])` for
cross-process targets, mirroring the self-path `process_info_self_list`. With a
non-empty `current_stacktrace`, `test_server:get_loc/1` returns the correct
`{Mod, Fun, Line}` MFL list, `test_server_sup` builds
`{timetrap_timeout, T, [MFL|...]}`, and `test_server_ctrl`'s 2-tuple arm
matches, rendering `failed: timeout`. Verified live: DREAM now reports
`=result failed: timeout, [{timer,sleep,...}]`, matching OTP. The
`ct_run_discovery_suite_matches_c_beam_oracle` acceptance (discovery_SUITE,
oracle `{5,3,{1,0}}`) includes `tc_timetrap_exceeds` as a regression guard.

**DT-CT-2: MVP differential, one prebuilt suite, pass + fail (gate:
summary + exit code match OTP). [GREEN 2026-06-16.]**
B-CT-TSSPIN is resolved. Root cause: `test_server_sup:timetrap/4` uses a
no-clause `receive after T`, which compiles to `Label; WaitTimeout` rather than
`Label; LoopRec; ...; WaitTimeout`. DREAM woke the parked timetrap for pending
signals, but the resumed code never crossed `LoopRec`, so the signal stayed
queued and `unpark_if_pending_signals` re-enqueued the process forever.
`WaitTimeout` now drains signals itself and only jumps back to the start label
when that label leads to a `LoopRec` scanner; no-clause receives keep waiting
when ordinary mailbox messages are present. Manual repro on 2026-06-16:
`dream ct_run -no_auto_compile -dir suites -suite trivial_SUITE -logdir <d>`
reaches `TEST COMPLETE, 2 ok, 2 failed of 4 test cases` and writes the
timestamped log tree. C BEAM oracle remains `ct:run_test/1` -> `{2,2,{0,0}}`
because the OTP `ct_run` CLI binary crashes early in this no-tty sandbox. The
committed acceptance
`ct_run_prebuilt_trivial_suite_matches_c_beam_oracle` now copies the prebuilt
`trivial_SUITE.beam` fixture into a temp suite dir and asserts DREAM's
`ct_run` exit status 1, final 2 ok / 2 failed summary, no boot-driver
slot-budget spin, and the timestamped CT log tree (`index.html`,
`all_runs.html`, `totals.info`, per-suite `suite.log`).

**B-CT-IOFMT RESOLVED 2026-06-15 (slot-1).** `dreamvm-bif-erlang`'s
`io:format/{2,3}` + `io:fwrite/{2,3}` now forward the OTP function-form
io_request `{put_chars, unicode, io_lib, format|fwrite, [Format, Args]}`
with `Format`/`Args` UNEVALUATED to an io-server (pid) device, routed
through `io_format.rs::format_to_io_pid`; local rendering is kept only for
the `Stdout`/`Stderr`/`PrimFileFd` fast paths. The deep-iolist
`["$tc_html", Format0]` Format reaches `test_server_gl:io_req/3` intact
(no BIF-side `badarg`), where it strips `"$tc_html"` and applies
`io_lib:format` itself. OTP refs verified against source: io.erl:1752-1755
(format/fwrite -> function form), io.erl:1734-1738 (modern-io_server
`bc_req` returns the request unchanged), test_server_gl.erl:307. Proven
failing-first + green both flip states in `dreamvm-bif-erlang`. The
end-to-end `{2,2,{0,0}}` CT-tally re-verification is owned by the CT lane
(not reachable from the `dreamvm-bif-erlang` worktree); this fix removes
the last BIF-protocol blocker between `dream ct_run` and that tally. The
historical analysis follows.

**RE-VERIFIED 2026-06-15 (slot-3) -- B-CT-APPEND CLOSED, B-CT-IOFMT WAS THE
GATE (now RESOLVED, above).** With `erlang:append_element/2` landed, a real
`dream ct_run -no_auto_compile -dir suites -suite trivial_SUITE -logdir <d>`
(the 2-pass/2-fail suite, OTP 29.0.1) now boots dist, writes the full log
tree, AND reaches `test_server:run_test_case_apply/1` + `init_per_suite`.
It then fails on the FIRST `ct_logs:init_tc/1 -> tc_io_format/3` call
(`ct_logs.erl:1283`) with `badarg`. `tc_io_format/3` does
`io:format(group_leader(), ["$tc_html", Format0], Args)` -- the format
string is a **deep iolist** prefixed with the magic `"$tc_html"`. DREAM's
`io:format/3` (`dreamvm-bif-erlang/src/io_format.rs::format_and_write`)
**renders the format locally** via `format_to_string` for ALL devices
(including io-server pids), then sends the rendered 3-tuple
`{put_chars, unicode, Binary}`. Two divergences from OTP: (1) `format_string`
rejects the deep iolist `["$tc_html", Format0]` (it walks the list expecting
integer codepoints, hits the `"$tc_html"` sub-list, returns `None` -> badarg)
BEFORE any send; (2) even on a flat format string, DREAM sends the
**rendered** form, not OTP's **function form**
`{put_chars, unicode, io_lib, format, [Format, Args]}` (io.erl:794 ->
io_request `{format,F,A} -> {put_chars,unicode,io_lib,format,[F,A]}`), so
`test_server_gl:io_req/3` (test_server_gl.erl:307-313) never sees
`[Format, Args]` to strip `"$tc_html"` and apply `io_lib:format` itself.
init_per_suite fails -> all 4 cases auto-skip. **DREAM tally:
`{0,0,0,4,...}` (0 ok / 0 failed / 4 skipped). C BEAM oracle: `{2,2,{0,0}}`
(verified live this session).** This is a `dreamvm-bif-erlang` (sibling)
fix; the launcher is GREEN. See `backlog.md` §10 B-CT-IOFMT for the full
repro + OTP citations.

**RE-VERIFIED 2026-06-15 (slot-2).** A real
`dream ct_run -no_auto_compile -dir suites -suite trivial_SUITE
-logdir <d>` (the 2-pass/2-fail suite) against the pinned OTP 29.0.1 now:
boots distributed (B-DIST), brings up the whole CT framework tree,
**writes the complete logdir tree matching C BEAM's structure** --
`index.html`, `all_runs.html`, `ct_default.css` + jquery assets, the
timestamped `ct_run.ct.<ts>/` dir with `totals.info` / `ctlog.html` /
`index.html`, and the per-suite `trivial_SUITE.logs/run.<ts>/` with
`init_per_suite.html`, `suite.log`, `suite.log.html` -- so GAP-2
(filelib + HTML log output) and GAP-3 (group-leader io capture) are
**effectively closed**: B-CT-GL works, captured io reaches the log tree,
not the console. CT then reaches **actual testcase execution**
(`test_server:run_test_case_apply/1`) and fails on the FIRST testcase
apply because **`erlang:append_element/2` is undefined on DREAM**
(`{undefined,[{erlang,append_element,2,...},{test_server,
run_test_case_apply,1,[..line 413..]},...]}`). `test_server` builds
every testcase apply-tuple with `erlang:append_element/2`, so all 4
cases fail `ct_framework:init_tc` identically and the run aborts with
`Test run failed!` (the suite.log records `=== Starting test, 4 test
cases` then the append_element EXIT). The C BEAM oracle for the same
suite is `ct:run_test/1 -> {2,2,{0,0}}` (verified live this session:
`TEST COMPLETE, 2 ok, 2 failed of 4 test cases`). DT-CT-2 completes
once **B-CT-APPEND** (`erlang:append_element/2`, `dreamvm-bif-erlang`)
lands -- one missing BIF, the only thing between DREAM and the
`{2,2,{0,0}}` tally. (Historical: blocked on B-CT-GL + B-CT-TRAP, both
now RESOLVED + verified.)

Empirical state (historical): `dream ct_run -dir suites -suite
trivial_SUITE -logdir <d> -no_auto_compile` boots distributed (B-DIST
done), clears the AC `unset_env` call (B-CT-AC done) and the
`io_lib:format("~4.10.0B",...)` timestamp path (B-CT-IOLIB done via
`integer_to_list/2`), and brings up the **entire CT framework server
tree** (`ct_util_server`, `ct_event`, `ct_config_server`,
`ct_default_gl`, `ct_logs`, `test_server_io`, `cth_log_redirect`, the
log `file_io_server` fds) -- then deadlocks before any testcase runs:
the boot-MFA process's `group_leader()` is **self, not the registered
`user`** io server, so CT's first `io:format` posts an `io_request` to a
non-io-server process that never replies; the io caller goes
`TrapWaiting`, the tree parks, the run queue drains, and the executor
reports `run queue drained while boot driver still alive`. The C BEAM
oracle for this exact suite IS captured: `ct:run_test/1` ->
`{2,2,{0,0}}` with the full logdir tree (index.html, all_runs.html,
per-suite ctlog.html, ct_default.css + jquery, totals.info), exit 0 for
the programmatic API (the `ct_run` CLI exit-code contract is `1` for the
failed cases). DT-CT-2 completes once B-CT-GL (boot-MFA GL ->`user`) and
B-CT-TRAP (top-level tail-call BIF trap) land -- both sibling-crate
(sched/interp/process), not launcher.

*Oracle (ADR 0008):*
1. Author a minimal `trivial_SUITE.erl` with `all/0 -> [pass_one, pass_two,
   fail_one, fail_two].`; the pass cases return `ok`, and the fail cases raise
   `{ct_expected_failure, Case}`. Compile it on **C BEAM** OTP 29.0.1 to
   `trivial_SUITE.beam` (committed as a prebuilt fixture).
2. Run `ct_run -no_auto_compile -dir <fixturedir> -suite trivial_SUITE
   -logdir <tmp>` on **C BEAM** -> capture the
   `{Ok, Failed, {UserSkip, AutoSkip}}` summary (here `{2,2,{0,0}}`) and
   the exit code (`1` = `EXIT_STATUS_TEST_CASE_FAILED`). This is the
   oracle.
3. Run the identical invocation on **DREAM** -> assert the same summary
   tuple (parse it from CT's stdout or the suite-result event) and the
   identical exit code.
*Gate:* DREAM matches C BEAM on the committed two-pass/two-fail prebuilt suite
(summary `{2,2,{0,0}}`, exit `1`). `-no_auto_compile` keeps this off GAP-1. It
proves the runner, result, exit-code, and basic log-tree path end to end with a
prebuilt suite. This is the MVP, the smallest end-to-end proof that common_test
runs as a drop-in.

**DT-CT-3 -- log/HTML output sanity (gate: GAP-2 closed for a single
run).** With the MVP suite, assert CT produces the expected logdir tree
(timestamped `ct_run.*` dir, per-suite + index HTML, the `suite.log`)
and that captured testcase io lands in the log, not the console (closes
GAP-3's group-leader path). *Gate:* the logdir exists with the expected
files and the fail case's reason text appears in the suite log, matching
C BEAM's log structure (structural match, not byte-identical -- timestamps
+ paths differ).

**DT-CT-4 -- runtime suite compilation (gate: GAP-1 closed).** Drop
`-no_auto_compile`; let CT run `compile:file(trivial_SUITE.erl,
[debug_info|...])` on DREAM and `code:load_abs` it, then run. *This is the
shared compiler-on-source prerequisite with typer DT-5 and dialyzer
DT-2/GAP-2* -- expect the compiler-app surface to surface its first
opcode/BIF gap here. *Gate:* the auto-compile run matches DT-CT-2's oracle
(same summary + exit code) starting from `.erl` source. Land *after* the
typer/dialyzer compiler-on-source work (or jointly), since they share the
surface.

**DT-CT-5 -- realistic single-node suite (gate: a non-trivial OTP-shaped
suite matches).** A suite using `init_per_suite`/`end_per_suite`,
`init_per_testcase`, a `groups/0`, a config (`-ct_config foo.cfg`), and a
skip. *Gate:* summary (incl. the `{UserSkip,AutoSkip}` element) + exit code
match C BEAM. Exercises the config-file path (`-ct_config` rename) and the
skip-accounting branch of `analyze_test_result` (`ct_run.erl:181-193`).

**DT-CT-6 (deferred / large) -- distributed CT + the full hook/cover/event
surface + the non-NORMAL modes.** `ct_peer`/`ct_slave` (multi-node),
`ct_master`, `-shell`/`-vts`, CT hooks (`-ch`), cover (`-cover`), the event
handler surface (`-event_handler`), and large-suite perf/soak. *Gate:*
per-feature differential; defer until the single-node MVP (DT-CT-2) is
green and a real consumer needs distributed/hooked suites.

### MVP vs deferred (explicit)

- **MVP (close CB-10's headline value):** DT-CT-1 + DT-CT-2 (+ DT-CT-3
  for log sanity) -- run a single **prebuilt** `_SUITE.beam` with one
  passing + one failing testcase on DREAM and match C BEAM's
  `{Ok,Failed,{UserSkip,AutoSkip}}` summary + exit code. Smallest
  end-to-end proof that common_test works as a drop-in, *without* DREAM
  having to run the OTP compiler.
- **Next:** DT-CT-4 (runtime suite compilation -- shares the
  compiler-on-source surface with typer DT-5 / dialyzer DT-2) + DT-CT-5
  (realistic single-node suite with config + skips).
- **Deferred (large, own gate):** DT-CT-6 -- distributed CT
  (`ct_peer`/`ct_slave`/`ct_master`), the hook/cover/event surface, the
  non-NORMAL modes (`-shell`/`-vts`), and large-suite perf. (Not a
  tombstone: the engineering reason to defer is that these gate *extra
  capability surfaces* -- multi-node, hooks, coverage -- not the core
  run/result/exit-code path the MVP proves. No internal consumer needs
  them until a distributed or hooked suite is the target.)

### Shared prerequisite flag

DT-CT-4 (CT auto-compile), **typer DT-5** (source mode), and **dialyzer
DT-2/GAP-2** (debug_info -> Core backend) all depend on the same thing:
**the OTP `compiler` app running clean on DREAM through the
`compile:file`/`debug_info` surface**. That work should be done once and
shared; sequence DT-CT-4 jointly with (or immediately after) the
dialyzer/typer compiler-on-source chunk rather than re-proving the
compiler per tool.

## 5. Key OTP citations

- C launcher: `erts/etc/common/ct_run.c:174` (`get_default_emulator`),
  `:196-244` (mode/name flag scan), `:267-278` (`-s ct_run script_start`
  + `-s erlang halt` for NORMAL_MODE), `:281-302` (the `-config` ->
  `-ct_config` / `-erl_args` -> `-ct_erl_args` rename pass), `:319,426`
  (`run_erlang` -> `execvp`).
- Entry point: `lib/common_test/src/ct_run.erl:83-125` (`script_start/0`
  reads `init:get_arguments/0`), `:127-170` (`script_start/1` spawns the
  runner, blocks on the result), `:172-208` (`analyze_test_result/2`),
  `:210-229` (`finish/3` -> `halt(ExitStatus, [{flush,false}])`).
- Exit-status contract: `ct_run.erl:46-48`
  (`EXIT_STATUS_TEST_SUCCESSFUL`=0, `_TEST_CASE_FAILED`=1,
  `_TEST_RUN_FAILED`=2).
- Auto-compile default + flag plumbing: `ct_run.erl:282-309`
  (`auto_compile` set true unless `-no_auto_compile`).
- Runtime suite compile: `ct_run.erl:2660-2720+` (`run_make/5` ->
  `ct_make`), `lib/common_test/src/ct_make.erl:288-296`
  (`compile:file(File, [report_errors, report_warnings | Opts])`),
  `:298-318` (`maybe_load` -> `code:load_abs`).
- App deps + module layout (probed): `common_test-1.31/ebin`
  (`{applications,[kernel,stdlib]}`; `test_server*` folded in; no
  standalone `test_server` app); `compiler-10.0.1/ebin` present.

## 6. Pointers

- Launcher seam + Class-A framing: `docs/design/compat-binary-tree.md`
  (CB-1 erlc launcher, CB-10 this sub-design). ct_run needs no CB-0
  named-boot resolver (it passes no `-boot`); it does require the
  distributed self-node boot (already up).
- Sibling sub-design (shares the compiler-on-source prerequisite):
  `docs/design/dialyzer-typer-compat.md` (CB-9; DT-2/GAP-2 + DT-5). The
  `compiler`-app-through-`compile:file`/`debug_info` work is shared with
  DT-CT-4 -- prove the compiler once, reuse across all three tools.
