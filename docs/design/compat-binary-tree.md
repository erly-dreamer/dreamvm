# Compat-binary tree -- design + sequencing

> A production-grade drop-in BEAM replacement must satisfy not just the
> emulator (`beam.smp`) but the whole `$ROOT/bin` surface that BEAM
> tooling (`rebar3`, `mix`, `gleam`, `dialyzer`, `common_test`,
> `erl_call`/`rpc`, version managers) shells out to. This doc inventories
> that surface, audits DREAM's current state against the real
> `dreamvm-cli` code, decides the architecture for each binary
> (native subcommand / ERLY-OWNED host / OTP-`.beam`-consumed), and
> sequences the work into landable chunks tied to concrete tooling
> unblocks.

The discipline anchors:

- **ADR 0012** -- DREAM consumes OTP's own `.beam` where it can. Several
  "binaries" are not native code at all: they are thin launchers around
  `erl` plus an OTP Erlang module (`erl_compile`, `escript`, `dialyzer`,
  `typer`, `ct_run`). DREAM does not reimplement them; it runs the OTP
  `.beam` on its own VM.
- **ERLY-OWNED routing** -- protocol/host machinery lives in erly
  (`erly-epmd*`, `erly-erldist*`, `erly-rpc*`, `erly-node-*`,
  `erly-*-host-*`); DREAM wraps it. A binary whose job is a protocol
  endpoint (epmd daemon, an `erl_call` RPC client) routes to an erly
  host, not a hand-rolled DREAM implementation.
- **simplicity.md** -- the simplest faithful surface. OTP ships ~17
  binaries; most are C launchers. DREAM does not need 17 Rust binaries.
  One multi-call binary (basename-dispatched, the busybox pattern) plus
  a small set of genuinely-standalone helpers is the faithful minimum.

## 1. The OTP binary/tool surface (authority + audit)

Authority: `~/github/erlang/otp/erts/etc/common/` (the C front-ends),
`erts/etc/unix/{run_erl,to_erl}.c`, `erts/epmd/src/`,
`lib/erl_interface/src/prog/erl_call.c`, and a real OTP-29.0.1 install at
`$ROOT = .../erlang/29.0.1`. Pinned reference is OTP 29.0.1 (`mise.toml`).

The single most important structural fact, verified against the install
and the C sources: **`$ROOT/bin/erl` is a ~1.4 KB `/bin/sh` wrapper**, not
a binary and not a symlink. It finds `ROOTDIR` by walking up for an
`erts-<vsn>` dir, sets `PROGNAME` from `$0`, and `exec`s
`$ROOTDIR/erts-<vsn>/bin/erlexec` (`bin/erl`, verified by `cat`).
`erlexec` is the real launcher that assembles the `beam` argv.

The C "tools" follow a uniform pattern, verified in the sources:

| Binary | What it actually is | Evidence |
|--------|--------------------|----------|
| `erl` | sh wrapper -> `erlexec` -> `beam` | `bin/erl` (install), `erlexec.c` |
| `erlc` | C front-end -> finds `erl`, execs `erl -mode minimal -boot no_dot_erlang -s erl_compile compile_cmdline -extra <args>` | `erlc.c:307-308` (`PUSH2("-boot","no_dot_erlang")`, `PUSH3("-s","erl_compile","compile_cmdline")`) |
| `escript` | C front-end -> `erl -noshell ... -run escript start -extra <args>` | `escript.c:515,528` (`PUSH("-noshell")`, `PUSH3("-run","escript","start")`) |
| `dialyzer` | C front-end -> `erl -boot no_dot_erlang -run dialyzer plain_cl` | `dialyzer.c:255-256` |
| `typer` | C front-end -> `erl -boot no_dot_erlang -run typer start` | `typer.c:182-183` |
| `ct_run` | C front-end -> `erl ... -s ct_run script_start` (with `-erl_args` split) | `ct_run.c:208,270-283` |
| `epmd` | standalone C daemon + client | `erts/epmd/src/epmd_srv.c` (daemon), `epmd_cli.c` (client) |
| `heart` | standalone C watchdog; pipes to the VM over an fd, reboots via an exec command on heartbeat loss | `heart.c:323` (`main`), `HEART_CMD`/`HEART_BEAT` protocol |
| `run_erl` | standalone C; runs a program in a detached pty writing a FIFO | `erts/etc/unix/run_erl.c` |
| `to_erl` | standalone C; attaches to a `run_erl` FIFO | `erts/etc/unix/to_erl.c` |
| `erl_call` | standalone C dist client (in `erl_interface`); connects to a node over the dist protocol + epmd, does RPC | `lib/erl_interface/src/prog/erl_call.c` |

So the surface partitions cleanly into three architectural classes:

- **Class A -- `erl` + an OTP `.beam` module** (`erlc`, `escript`,
  `dialyzer`, `typer`, `ct_run`). Per ADR 0012, DREAM does NOT
  reimplement these; it runs the OTP module on its own VM. The work is a
  thin launcher (a fixed flag prefix) plus making the module loadable on
  the code path.
- **Class B -- protocol endpoints** (`epmd` daemon, `erl_call`). These
  are ERLY-OWNED: the protocol lives in erly (`erly-epmd*`,
  `erly-erldist*`, `erly-rpc*`); DREAM wraps a host.
- **Class C -- OS-level process plumbing** (`heart`, `run_erl`,
  `to_erl`). No VM, no protocol parity -- just Unix process/pty
  mechanics. Native Rust, or vendored, or out-of-scope.

### 1a. Current-state audit (verified against the code, not the backlog)

The backlog has repeatedly overstated open work; every "done/partial"
below is cited to the actual `dreamvm-cli` source.

| Item | State | Evidence |
|------|-------|----------|
| `erl` (interactive) | **DONE** | `main.rs:180` `Command::Erl`; `daemon_cmd.rs:run` with `--shell`; raw-mode pty REPL verified green (recent commits). |
| `erl` (non-interactive `-noshell -eval/-s/-run`) | **DONE** | `run_erl_shim_inner` dispatches `-eval` as `Apply(erl_eval, eval_str, [Bin])`, `-s`/`-run` as `Apply`, and propagates `erlang:halt/0,1,2` to the process exit code. Inline argv tokens are escaped before the vm.args bridge reparses them, so `-eval` string literals survive command-line forwarding. |
| argv[0] shim dispatch | **PARTIAL** | `OTP_SHIM_NAMES = ["erl","iex","elixir","mix"]` (`main.rs:38`). Missing: `erlc`, `escript`, `gleam`. No per-flag erlexec-arity table -- `erl_shim_wants_shell` (`daemon_cmd.rs:439`) uses a fixed-arity match (zero-value `-noshell`/`-noinput`/`-nouser`); the documented `-env FOO -noshell` divergence stands. |
| `-args_file` expansion | **DONE** | `run_as_erl` expands `-args_file` before the shell decision (`daemon_cmd.rs:316-343`). |
| `-config` (sys.config) multi-file last-wins | **DONE** | `daemon_cmd.rs:1796-1818`. |
| `-boot` (`.boot` script) | **PARTIAL** | `--boot` flag parsed (`daemon_cmd.rs:175`); `BootExecutor` runs a supplied `.boot`. `start_clean`/`no_dot_erlang` *named* boot resolution is the gap (the erlc/escript/dialyzer launchers all pass `-boot no_dot_erlang` by basename, expecting the `.boot` file in `$ROOT/bin`). |
| release-layout discovery | **DONE** | `release_layout.rs` (`start_erl.data` parse, `autodetect_release_root`, sys.config/vm.args resolution; OTP `erlexec.c::get_start_erl_data` cited). |
| `.erlang` startup file | **PARTIAL** | `read_erlang_startup_file` (`daemon_cmd.rs:2620`) is a stub on the lazy-load path: stdlib not preloaded, so `c:erlangrc/0` would `{error,nofile}`. The `.boot`-path case works for free (the script ends with `{apply,{c,erlangrc,[]}}`). Blocked on eager-stdlib (Chain C). |
| `elixir`/`iex` launcher | **DONE (launcher + code path)** | `elixir`/`iex` are now dedicated launchers (`main.rs::elixir_erl_flags`/`iex_erl_flags`), NOT pass-through `OTP_SHIM_NAMES` members. `elixir` assembles `-noshell -elixir_root <root>/lib -pa <root>/lib/elixir/ebin -s elixir start_cli -extra <args>`; `iex` is the `-user elixir +iex` interactive variant. `discover_elixir_root` resolves `<root>` (`DREAM_ELIXIR_ROOT` or the `elixir`/`iex` on PATH). `-elixir_root` is honoured via `init:get_argument` (`elixir:start/2` `code:add_pathsa`'s the sibling eex/iex/logger/mix ebins), and `configure_code_path` brings kernel/stdlib onto the path for the Elixir `-noshell` launch. Boot reachability: see CB-3 below. |
| `mix` launcher | **DONE (launcher wiring)** | `mix` is a dedicated launcher (`main.rs::mix_erl_flags`), NOT a pass-through `OTP_SHIM_NAMES` member. Assembles `elixir_erl_flags(["-S", "mix"] + user_args)` -- byte-equivalent to `elixir -S mix <args>` (verified via `ELIXIR_CLI_DRY_RUN=1`). Basename dispatch + `dream mix` subcommand both route through `mix_erl_flags`. Boot end-to-end is throughput-constrained (same perf cliff as `elixir`/`iex` CB-3). |
| `-heart` flag | **STUBBED (additive)** | accepted without spawning `heart(1)` -- `check_start_heart/0` sees `error` and throws `no_heart` (`dream-cli.md:220-234`). Documented divergence from C BEAM (which *attempts* the spawn). |
| EPMD registration | **DONE (client)** | node registers via `erly-epmd-tokio` client at `[dist] epmd` / `--epmd-address` (default `127.0.0.1:4369`); requires an *external* epmd daemon. `erly-epmd` is **client-only** (verified: `erly-epmd/src/lib.rs` is a "sans-io client" -- no server/daemon). |
| `erlc` | **DONE (compiles end-to-end)** | `dream erlc`/basename launcher + kernel IO tree + `term_to_binary` `deterministic` -> a real `.erl` compiles to a `.beam` behaviourally identical to OTP-erlc (`tests/dream_erlc_compile.rs`). |
| `escript` | **DONE (all three script kinds run)** | `dream escript`/basename launcher (`main.rs::escript_erl_flags` + `parse_shebang_args`) runs OTP's own `escript.beam` (ADR 0012). Source, precompiled-`.beam`, and archive (basename + `-escript main`) kinds all match OTP-29 on stdout + exit code (`tests/dream_escript_run.rs`). |
| `epmd` (daemon) | **MISSING** | client only; no daemon. Decision open (see 2a). |
| `heart` | **MISSING** | flag stubbed; the external binary is never provided. |
| `run_erl` / `to_erl` | **MISSING** | no detached-console support. |
| `erl_call` | **MISSING as a binary** | but the RPC substrate exists: `erly-rpc`/`erly-rpc-tokio`/`erly-erldist-tokio` are already `dreamvm-cli` deps and `cluster status` already does transient-dist RPC (`Cargo.toml:75-81`). |
| `dialyzer` / `typer` | **MISSING** | needs its own sub-design (large). |
| `ct_run` | **MISSING** | needs its own sub-design. |
| `gleam` | **N/A (external)** | gleam is a Rust binary shipped by the Gleam project; it shells out to `erl`/`escript`. DREAM provides the targets, not `gleam` itself. |
| FHS / `which erl` layout | **NOT DECIDED** | `release_layout.rs` discovers a *release* tree; there is no install-layout decision for `$PREFIX/bin/erl -> dream`. |
| version-manager plugin | **MISSING** | no asdf/mise/kerl plugin. |

**Verified-already-done (backlog overstatements to retire):**

1. `-eval` is **not** a gap. `run_erl_shim_inner` dispatches it via
   `erl_eval:eval_str`. The backlog's "`-eval` full dispatch (Chain C
   second half)" is stale for the daemon/`-noshell` path; what remains
   gated on Chain C is only the *lazy-load `.erlang`* path (no stdlib
   preloaded), not `-eval` itself.
2. `-args_file` expansion before the shell scan is done (`run_as_erl`).
3. Multi-`-config` last-wins is done.
4. Release-layout discovery (`start_erl.data`) is done.

## 2. Per-binary architecture decisions

### Class A: `erl` + OTP `.beam` (consume, do not reimplement -- ADR 0012)

All five are the same shape: a launcher that invokes the DREAM emulator
with a fixed flag prefix and the user args after `-extra`, plus the OTP
module on the code path. **DREAM does not write a Rust `erlc`.** It runs
OTP's `erl_compile.beam`.

- **`erlc`** -> native dispatch. **DONE (end-to-end compile).** Basename
  `erlc` (or `dream erlc`) assembles `-noinput -mode minimal -boot
  no_dot_erlang -s erl_compile compile_cmdline -extra <args>`
  (`main.rs::erlc_erl_flags`, verified against `erlc.c:307-311`) and routes
  through the existing `run_as_erl` machinery, consuming OTP's own
  `erl_compile.beam` + `compile.beam` (ADR 0012). `dream erlc foo.erl`
  produces a `.beam` whose functions return results identical to
  OTP-29.0.1-erlc's output (differential test:
  `crates/dreamvm-cli/tests/dream_erlc_compile.rs`). Two substrate fixes on
  top of CB-0 closed the path:
  1. **Kernel IO tree (`standard_error` + `user`).**
     `erl_compile:compile_cmdline1/1` spawns a worker that does
     `group_leader(whereis(standard_error), self())`
     (`lib/stdlib/src/erl_compile.erl:71-72`) before writing output. OTP's
     real `standard_error` kernel_sup child (`{standard_error, start_link,
     []}`, `kernel.erl:124`) drives the `prim_tty` NIF stack, which DREAM
     does not load, so the `restart => temporary` child dies and the name
     was unbound -- `group_leader(undefined, _)` raised `badarg`. The daemon
     now brings up a faithful headless io_server under `standard_error`
     (output routed to host stderr via `io:put_chars/2`'s BIF intercept) and
     `user` during boot (`daemon_cmd.rs::register_kernel_io_processes` ->
     `dreamvm_user_io:ensure_kernel_io/0`), idempotently (each name is
     `whereis`-guarded, so a real `user_drv` still wins `user`). The full
     `prim_tty`-backed `standard_error`/`user_drv` stack remains a documented
     follow-up; the registered names + io_server protocol shapes match OTP.
  2. **`term_to_binary/2` `deterministic`/`local` options.** `beam_asm`'s
     literal-table pass calls `term_to_binary(Lit, [{minor_version,2},
     deterministic])` (`beam_dict.erl::my_term_to_binary/1`); DREAM's
     option parser rejected `deterministic` with `badarg`, crashing the
     final assembly pass. Now accepted-and-validated (no output change --
     DREAM's encoder is already deterministic), with OTP's `deterministic &&
     local` mutual-exclusion enforced (`external.c::parse_t2b_opts`).
- **`escript`** -> native dispatch. **DONE (all three script kinds run).**
  Basename `escript` (or `dream escript`) assembles `-noshell -boot
  no_dot_erlang [%%!-row args] -run escript start -extra <script> <args>`
  (`main.rs::escript_erl_flags`, verified against `escript.c::main` +
  `append_shebang_args`) and routes through `run_as_erl`, consuming OTP's own
  `escript.beam` (ADR 0012). The shared kernel-IO bring-up (CB-1) supplies
  `standard_error`/`user`. `dream escript foo` produces stdout + an exit code
  identical to OTP-29's `escript` across all four classified forms (differential
  test: `crates/dreamvm-cli/tests/dream_escript_run.rs`):
  - **source** (`escript.erl::interpret/4` via `erl_eval`),
  - **beam** (`code:load_binary/3`),
  - **archive, basename module** (`set_primary_archive/4`),
  - **archive, `-escript main <M>`** (the `%%!`-row splice ->
    `init:get_argument(escript)` -> `parse_archive/2`'s `{ok,[["main",M]]}`).

  Three substrate fixes landed on top of the launcher to make the path
  OTP-faithful:
  1. **`%%!` shebang-arg splice** (`main.rs::parse_shebang_args`). The C
     front-end (`escript.c::append_shebang_args`) splices the `%%!` row's args
     before `-run escript start`; without it an archive escript that names its
     module via `-escript main <M>` falls back to the script basename and fails
     `undefined function <basename>:main/1`. DREAM reads the row line-by-line
     from raw bytes (an archive escript is binary after its text header, so a
     UTF-8 `read_to_string` would silently drop the row).
  2. **Primary-archive ROOT module resolution** (`code_path.rs::which` /
     `read_module_bytes` Case 4). `escript:create/2` lays a simple archive out
     with the `.beam` at the ZIP root (no `<app>/ebin/`), so
     `enumerate_archive_ebin_dirs` adds no virtual code-path entry. A root-level
     lookup mirrors `erl_prim_loader`'s primary-archive resolution. The
     rebar3-style `<app>/ebin/` layout still wins first.
  3. **`halt/N` first-writer-wins exit code** (`dreamvm-interp`
     `maybe_arm_halt_drain`). DREAM's drain-to-quiescence design lets the
     *calling* process run on past its own `halt` until the run queue quiesces,
     so a script `main` that does `halt(7)` then returns would have its 7
     clobbered by escript's trailing `my_halt(0)` in `escript:run/2`. Honouring
     first-writer-wins on the per-process halt arming (the VM-global `halt_cell`
     was already first-writer-wins) makes the observable exit code match OTP.
     Residual: the run-past-halt itself (a script that prints after `halt`)
     remains a documented drain-design divergence -- see
     `docs/process/escript-verify-investigation.md`.

  And one shared launcher fix: **OTP-tool launcher quiet mode**
  (`daemon_cmd.rs::QUIET_LAUNCHER` / `notes_quiet`). `escript`/`erlc`/`erl`
  reach the VM via `run_as_erl`; the `dreamvm daemon: ...` progress notes (and
  the DREAM banner) are demoted to `tracing` so stdout carries only the
  program's output -- the escript stdout contract every downstream tool
  (rebar3, gleam, mix shell-outs) depends on. Recoverable via `DREAM_LOG=info`.

  **rebar3 headline**: `dream escript rebar3 version` now launches rebar3's own
  code end-to-end (escript archive boot -> `rebar3:main/1` -> `init_config/0`).
  The `erlang:phash/2` BIF gap (`dict:store/3` -> `dict:get_slot/2` ->
  `erlang:phash(Key, N)`, hit from `rebar_state:new/1`) is closed -- a
  bit-for-bit `make_hash` reproduction with a differential oracle against
  OTP-29.0.1 (`dreamvm-bif-erlang/tests/phash_oracle.rs`). The next cliff is
  `{badmatch,undefined}` in `rebar3:run_aux/2` (a fresh chunk, tracked in
  `docs/process/rebar3-empirical-investigation.md`).
- **`dialyzer`** / **`typer`** -> native dispatch
  (`-run dialyzer plain_cl` / `-run typer start`), but the *apps* behind
  them (`dialyzer`, `hipe`-free PLT machinery, `compiler`, `syntax_tools`)
  are large and exercise BIFs DREAM has not differentially proven on this
  path. **Needs its own sub-design** (`docs/design/dialyzer-typer.md`,
  not written here). Lower priority: it gates *type-checking* CI, not the
  build/run loop.
- **`ct_run`** -> native dispatch (`-s ct_run script_start` with the
  `-erl_args` split, `ct_run.c:208`). The `common_test` app is large
  and stateful (test-spec parsing, hooks, the CT master). **Needs its own
  sub-design** (`docs/design/ct-run.md`). Lower priority than the build
  loop.

The unblocking dependency shared by all of Class A is the **named-boot
resolver** (**CB-0, DONE**): `-boot no_dot_erlang` / `-boot start_clean`
resolve the `.boot` file the way OTP's emulator does. NB the resolution is
*not* in `erlexec` (it passes `-boot <name>` through verbatim) -- it is in
`init.erl::get_boot/2`: try `<value>.boot` as-given (relative to CWD), then
fall back to `$ROOT/bin/<name>.boot`, with a `$ROOT/`-prefix rewrite case.
DREAM mirrors this in `daemon_cmd.rs::resolve_boot_value`, with `$ROOT`
discovered via `discover_otp_root` (`DREAM_OTP_ROOT` or the `erl` on PATH's
`code:root_dir()`). `run_as_erl` lifts `-boot <value>` out of the flag
stream (`extract_boot_flag`) so `run_boot_script` drives it. This one chunk
unblocks erlc, escript, dialyzer, typer, ct_run, *and* `gleam` (which passes
`-boot start_clean`).

Two faithful substrate fixes landed alongside CB-0 because the
`no_dot_erlang` boot script exercises code paths a synthetic DREAM boot
never had:

1. **Boot driver accepts a kernelProcess returning `ignore`.** OTP's
   `init.erl::new_kernelpid/3` matches `{_Name, ignore}` and simply does
   not record the process; `heart:start/0` returns `ignore` when `-heart`
   is unset. DREAM's `dreamvm_boot_driver.erl` previously treated any
   non-pid return as `{bad_return, _}`. Fixed (a new `ignore -> ok` clause).
2. **`erl_prim_loader` loader config is seeded.** The C emulator starts
   `erl_prim_loader` (efile mode) before `init`, so `code_server:init/3`'s
   `erl_prim_loader:get_loader_config/0` (a `persistent_term:get(
   erl_prim_loader)`) answers. DREAM does its own module loading and never
   starts `erl_prim_loader`, so `run_boot_script` now seeds
   `persistent_term:put(erl_prim_loader, {efile, undefined})` (the value
   `prim_init/0` sets) before driving the script. `get_cwd/0` then routes
   through `prim_file:get_cwd/0`, which DREAM implements.

### Class B: protocol endpoints (ERLY-OWNED)

- **`epmd` daemon** -- **DECISION: ship our own, ERLY-OWNED.** Rationale:
  (1) erly already owns the EPMD wire protocol on the client side
  (`erly-epmd`, sans-io), so the encode/decode is in-house and a server
  is the symmetric completion -- a new `erly-epmd-host-{core,tokio}`
  alongside the existing client crates, wrapped by DREAM. (2) A
  drop-in BEAM replacement that *requires* a system OTP epmd to be
  installed and running is not actually drop-in. (3) The daemon is small
  (`epmd_srv.c` is a single-purpose registry over TCP/4369).
  *Faithful default*: DREAM auto-starts an embedded epmd the way
  `erlexec` does (spawns `epmd -daemon` if `4369` is unbound) UNLESS
  `-start_epmd false` / `ERL_EPMD_PORT` points at an external one --
  matching OTP's `net_kernel` auto-start semantics. Until the host
  lands, the current behaviour (register against a system epmd) stays as
  the fallback; this is the one Class-B item with a real
  ship-vs-piggyback choice, and the choice is **ship**, because
  client-only leaves the "drop-in" claim false.
- **`erl_call`** -- **DECISION: native `dreamvm` subcommand over the
  ERLY-OWNED RPC path.** The substrate already exists in the CLI
  (`erly-rpc`, `erly-rpc-tokio`, `erly-erldist-tokio`; `cluster status`
  already issues transient-dist RPC, `Cargo.toml:75-81`). `erl_call` is
  a thin CLI over `connect + ei_rpc + apply` -- map its flags
  (`-a M F Args`, `-name`/`-sname`, `-c cookie`, `-s` start-if-absent)
  onto the existing RPC machinery. *Prerequisite for the legacy `rex`
  path*: `rex` gen_server auto-start on distributed boot (backlog),
  because `rpc:call` routes through `rex`. `erl_call`'s own
  `-a`/`ei_rpc` path does not strictly need `rex` (it can target any
  registered name), so the subcommand can land ahead of `rex`.

### Class C: OS process plumbing (native or out)

- **`heart`** -- native Rust helper (small) OR keep the additive-stub
  posture. The flag is already accepted; the external binary matters
  only for self-restart-on-hang. *Decision*: native Rust `heart` helper
  in a later chunk (the protocol is a trivial fd ping/pong +
  `HEART_CMD` exec), but **lower priority** -- production `mix release`
  scripts pass `-heart` and DREAM already survives that (stub). Promote
  when a deployment actually needs hang-detection auto-restart.
- **`run_erl` / `to_erl`** -- native Rust pty pair, OR out-of-scope for
  v0.6. These serve the *embedded-target detached console* use case
  (`bin/start` -> `run_erl`); modern deployments use systemd +
  `journalctl`, which DREAM already supports (sd_notify, SIGTERM drain).
  *Decision*: **CONTINGENT / lower-priority.** Provide only if a target
  deployment uses the `run_erl` console; the systemd path covers the
  common case.

### `erl` itself + FHS / `which erl` (the install-layout decision)

OTP's `which erl` resolves to `$ROOT/bin/erl`, a sh wrapper that finds
`erts-<vsn>` and execs `erlexec`. DREAM's faithful analogue:

- **DECISION: a single multi-call binary (`dreamvm`), basename-dispatched
  (busybox pattern), installed at `$PREFIX/bin/dreamvm` with
  `erl`/`erlc`/`escript`/`iex`/`elixir`/`mix`/`epmd`/`erl_call` as
  symlinks (or tiny exec-wrappers) to it.** This is simpler than OTP's
  per-tool C binaries (simplicity.md) and is already the direction the
  code took (`argv0_basename` + `OTP_SHIM_NAMES`, `main.rs:38-58`). It
  also subsumes the proposed `dreamvm-compat-bins` umbrella crate
  (backlog 948-951): **one `[[bin]]` + symlinks beats twelve `[[bin]]`
  targets** -- reject the multi-bin umbrella unless a specific tool needs
  a genuinely different `main` (none identified; even OTP shares
  `get_default_emulator` across all of them).
  - `which erl` resolves because the installer drops the `erl` symlink
    on `PATH`. No `erts-<vsn>` walk is needed (DREAM is one binary, not a
    versioned ERTS tree) -- but the install must still expose a
    `$ROOT`-shaped layout (`$ROOT/bin`, `$ROOT/lib/<app>-<vsn>/ebin`,
    `$ROOT/releases/`) so OTP code that calls `code:root_dir/0` and the
    Class-A launchers that resolve `$ROOT/bin/no_dot_erlang.boot` find
    what they expect. The OTP stdlib `.beam` set ships under
    `$ROOT/lib` (DREAM consumes OTP `.beam`; ADR 0012). Recursion guard
    already exists for the `erl`-resolves-to-dream case
    (`DREAMVM_OTP_DISCOVERY`, `main.rs:227`).
- **basename-aware dispatch** is the seam for the `iex`/`mix` IEx-shell
  fix and for adding `erlc`/`escript`: extend `OTP_SHIM_NAMES` and route
  each basename to its fixed flag-prefix assembler.

### erlexec-arity table (resolve the open divergence)

`erl_shim_wants_shell` (`daemon_cmd.rs:439`) groups values by "non-flag
tokens follow their flag" with a fixed-arity match only for the
zero-value suppressors. The documented divergence (`-env FOO -noshell`
read as two flags instead of `-env` taking two values) is real. **Faithful
fix: a small per-flag arity table** mirroring `erlexec.c`'s known flags
(`-env` takes 2, `-config` takes 1, `-boot` takes 1, etc.), so the value
scan consumes the right token count before the next flag is recognised.
Scope: a static table + the scan loop using it. **Priority: medium** --
no current tool trips it (verified: `mix`/`rebar3`/`gleam` boot lines do
not pass `-env` before `-noshell`); land it with the basename-dispatch
chunk so the shim is faithful when a tool does.

### Version-manager plugin

- **DECISION: an asdf/mise plugin (one plugin serves both -- mise reads
  asdf plugins), kerl out-of-scope.** kerl builds OTP from source; DREAM
  is not OTP-from-source, so a kerl plugin is a category error. The
  asdf-style plugin is a thin `bin/{list-all,download,install}` shell
  script set that fetches a DREAM release and lays out the `$ROOT`
  structure above. **Priority: low / CONTINGENT** -- it is packaging, not
  capability; land after the install layout is fixed.

## 3. Sequenced chunks (priority by tooling unblock)

Priorities are by *what real tooling each unblocks*. Chain C (named-boot
resolver + eager-stdlib) is the shared prerequisite for most of Class A.

**P0 -- build/run loop (unblocks the BEAM-developer first-day flow).**

1. **CB-1 `erlc` basename + launcher.** **DONE (compiles end-to-end).**
   `erlc` dispatches via `main.rs::erlc_erl_flags` (a dedicated launcher, NOT
   a member of the pass-through `OTP_SHIM_NAMES` -- it prepends the prefix)
   and `dream erlc <args>` as a clap subcommand; both assemble `-noinput
   -mode minimal -boot no_dot_erlang -s erl_compile compile_cmdline -extra
   <args>` and run it through `run_as_erl`. The boot runs to completion,
   reaches `erl_compile:compile_cmdline`, the kernel IO tree
   (`standard_error` + `user`) is registered, and the assembler's
   `term_to_binary(_, [..,deterministic])` call succeeds -- `dream erlc
   foo.erl` writes a `.beam` behaviourally identical to OTP-erlc's
   (`tests/dream_erlc_compile.rs`). *Prereq:* CB-0 (named-boot resolver,
   done). *Unblocks:* compiling `.erl` -> `.beam` without a system OTP;
   `rebar3` compile step; `mix` Erlang-source compile; the shared IO bring-up
   also unblocks CB-2 (escript) + CB-3 (Elixir) on the stderr side.
2. **CB-0 named-boot resolver.** **DONE.** Resolve `-boot start_clean` /
   `-boot no_dot_erlang` via `init.erl::get_boot/2`'s search (as-given
   `.boot` then `$ROOT/bin/<name>.boot`). *Unblocks:* CB-1, CB-2, and
   `gleam` (passes `-boot start_clean`). Listed after CB-1 in numbering but
   **landed first** (shared prereq).
3. **CB-2 `escript` basename + launcher.** **DONE (all three script kinds
   run).** `escript` dispatches via `main.rs::escript_erl_flags` (a dedicated
   launcher with the `%%!`-row splice, NOT a pass-through `OTP_SHIM_NAMES`
   member) and `dream escript <args>` as a clap subcommand; both assemble
   `-noshell -boot no_dot_erlang [%%!-args] -run escript start -extra <script>
   <args>` and run it through `run_as_erl`, consuming OTP's `escript.beam`
   (ADR 0012). Source / beam / archive (basename + `-escript main`) all match
   OTP-29 stdout + exit code (`tests/dream_escript_run.rs`). *Unblocks:*
   `rebar3` (it IS an escript -- now runs to completion: `rebar 3.25.1 on
   Erlang/OTP 29 Erts 17.0.1`, exit 0, ~12s wall post-O(1)-call-win vs ~90s
   prior; C BEAM is 0.15s; see POST-O(1)-WIN note in
   `docs/process/rebar3-empirical-investigation.md`), Gleam's escript
   shell-outs, any escript-packaged tool.
4. **CB-3 Elixir release-bundle boot.** **LAUNCHER DONE; ELIXIR BOOTS
   (IO.puts completes); THROUGHPUT-CONSTRAINED (11s vs 0.2s C BEAM).** `elixir`/`iex` are now dedicated launchers
   (`main.rs::elixir_erl_flags`/`iex_erl_flags`), NOT pass-through
   `OTP_SHIM_NAMES` members. `elixir` assembles `-noshell -boot no_dot_erlang
   -elixir_root <root>/lib -pa <root>/lib/elixir/ebin -s elixir start_cli
   -extra <args>` (verified against `bin/elixir` via `ELIXIR_CLI_DRY_RUN=1`);
   `iex` is the `-user elixir +iex` interactive variant. The install root is
   resolved by `discover_elixir_root` (`DREAM_ELIXIR_ROOT` or the
   `elixir`/`iex` on PATH). Per ADR 0012 DREAM consumes Elixir's own `.beam`
   set: `-elixir_root` is honoured through `init:get_argument`, so
   `elixir:start/2` `code:add_pathsa`'s the sibling `eex`/`ex_unit`/`iex`/
   `logger`/`mix` ebins; the injected `-boot no_dot_erlang` brings up
   `application_controller` before `application:ensure_all_started(elixir)`,
   and `configure_code_path` puts kernel/stdlib on the path. The shared kernel-
   IO bring-up (CB-1) supplies `standard_error`/`user`.

   **Finding (bounded smoke, `tests/dream_elixir_smoke.rs`):** the launcher
   dispatches `elixir:start_cli/0`, the boot LOADS Elixir's `.beam` and reaches
   `application:ensure_all_started(elixir)` -- then loading/starting the
   ~271-module, 6-app Elixir tree hits the **same dispatch/memory cliff as
   rebar3 (~90s) and typer (~10 GB)**: under a 3 GB / 30s budget it
   OOM-aborts in ~2s before `IO.puts/1` prints. Two distinct gates were
   crossed: (a) without `-boot`, the boot fails fast with `{noproc,
   application_controller}` (FIXED by injecting `-boot no_dot_erlang`); (b)
   with the app controller up, the run is purely perf-blocked on the
   dispatch loop (the documented v0.6 perf lever, NOT a launcher/code-path
   gap). The end-state DoD test (`dream_elixir_io_puts_matches_system`) is
   `#[ignore]`d-with-reason and flips green once the dispatch loop is fast
   enough to boot Elixir within budget.

   **POST-O(1)-WIN RE-PROBE (2026-06-13, 4G / 120s cap, release build):**
   `dream elixir -e 'IO.puts(:ok)'` **COMPLETES** -- "ok" printed, exit 0,
   wall time 11.2s. This is a correctness milestone: Elixir boots end-to-end
   on DREAM. C BEAM does the equivalent `elixir -e 'IO.puts(:ok)'` in ~0.2s;
   DREAM is ~56x slower. The OOM at 3G / 2s is gone; the residual wall is
   pure throughput. The DoD test (`dream_elixir_io_puts_matches_system`)
   remains `#[ignore]`d pending the throughput lift -- it needs <30s to flip.

   Memory: 4G virtual cap is not hit; peak RSS under 400MB for the 11s run.

   **Concrete next step for CB-3:** lift the intra-module interpreter
   throughput (the headline v0.6 perf lever). Profiling evidence (see
   `docs/process/rebar3-empirical-investigation.md` POST-O(1)-WIN section):
   - Raw intra-module throughput: fib(35) 3.1s DREAM vs 0.15s C BEAM (~20x).
   - Hot path: `erl_scan`/`erl_parse` during Elixir app loading (identical to
     rebar3's `.app` parse path). Largest single gap: 0.75s in `erl_scan` with
     no cross-module dispatch events.
   - Sub-levers: (1) cons-spine clone O(n) elimination (`term_to_vec` takes
     `&Term` and clones; should take `Term` by move); (2) `eval_operand`
     bounds-check elision for the hot register-read path.
   No launcher, code-path, or BIF gap remains; the wall is throughput only.
   After that: un-ignore the DoD test. The `mix` launcher (`elixir -S mix`)
   is **DONE** (wiring landed; boot is throughput-constrained).
   *Unblocks:* `iex -S mix`, `mix test`, `mix release` (the v0.6 acceptance
   first-day flow).

**P1 -- distribution/ops tooling.**

5. **CB-4 install layout + `which erl` + basename dispatch + arity
   table. [TOP FUNCTIONAL PRIORITY 2026-06-15 -- the drop-in goal.]**
   Single `dreamvm` binary, `$ROOT`-shaped install, symlinks for each
   basename, erlexec-arity table folded into `erl_shim_wants_shell`. Now
   includes **CB-4f** (flag-surface support-class + raise-on-unsupported
   discovery engine -- see `compat-binary-install-and-arity.md` §4). This
   is what makes the binaries genuinely drop-in (PATH + faithful flags +
   a self-generating map of missing flags); promoted ahead of the rest of
   the functional queue. The shared dispatch-perf wall is a SEPARATE
   deferred concern (do not couple).
   *Unblocks:* `which erl`-based discovery (version managers, `rebar3`'s
   `erl` lookup, Elixir's launcher scripts), and makes the shim faithful.
6. **CB-5 `epmd` daemon (ERLY-OWNED).** New `erly-epmd-host-{core,tokio}`
   (server side of the existing client protocol); DREAM auto-starts it
   like `erlexec` unless pointed at an external epmd. *Unblocks:* a truly
   self-contained distributed node (no system epmd install required);
   `epmd -names`/`-daemon` CLI parity.
7. **CB-6 `erl_call` subcommand.** Native CLI over `erly-rpc-tokio` +
   `erly-erldist-tokio` (substrate already a CLI dep). *Unblocks:* shell
   scripts / CI that drive a node via `erl_call -a`; `rpc`-style remote
   apply. *Soft prereq:* `rex` auto-start (backlog) for the legacy
   `rpc:call`-via-`rex` path; `erl_call -a` itself can land first.

**P2 -- contingent / large / own sub-design.**

8. **CB-7 `heart` native helper.** fd ping/pong + reboot-exec. CONTINGENT
   on a deployment needing hang-detection auto-restart (the flag is
   already survivable as a stub).
9. **CB-8 `run_erl`/`to_erl`.** CONTINGENT on a detached-console
   deployment; systemd path covers the common case.
10. **CB-9 `dialyzer`/`typer`.** Own sub-design
    (`docs/design/dialyzer-typer.md`); large; gates type-check CI only.
11. **CB-10 `ct_run`.** Own sub-design (`docs/design/ct-run.md`); large;
    gates `common_test` suites.
12. **CB-11 asdf/mise plugin.** Packaging; after CB-4.

## 4. What needs its own sub-design vs IN-now

- **IN-now (this doc's chunk sequence):** CB-0..CB-6 (`erlc`, `escript`,
  Elixir bundle, install layout + arity table, `epmd` daemon, `erl_call`).
- **Own sub-design (large, deferred):** `dialyzer`/`typer` (CB-9, a
  `docs/design/dialyzer-typer.md`); `ct_run` (CB-10, a
  `docs/design/ct-run.md`). Both run an entire OTP app on the VM and need
  their own BIF-surface and differential-oracle plan.
- **CONTINGENT (provide on demand):** `heart` native helper,
  `run_erl`/`to_erl`, the asdf/mise plugin.
- **External (DREAM provides targets, not the binary):** `gleam` (a Gleam
  Rust binary that shells out to `erl`/`escript`/`erlc` -- unblocked by
  CB-0/CB-1/CB-2, then smoke `gleam run`).

## 5. Rejected / superseded

- **`dreamvm-compat-bins` umbrella crate with twelve `[[bin]]` targets**
  (backlog 948-951) -- **rejected** in favour of one `dreamvm` multi-call
  binary + basename symlinks (busybox pattern). OTP's own tools share a
  single `get_default_emulator`/launcher shape; twelve separate `main`s
  buy nothing and cost twelve build targets. simplicity.md.
- **Reimplementing `erlc`/`escript`/`dialyzer` in Rust** -- rejected
  (ADR 0012). They are OTP Erlang modules; DREAM runs the `.beam`.
- **Client-only epmd as the production posture** -- rejected; a drop-in
  replacement must not require a system OTP epmd. Ship the daemon
  (CB-5).
- **kerl plugin** -- out-of-domain (kerl builds OTP from source).
