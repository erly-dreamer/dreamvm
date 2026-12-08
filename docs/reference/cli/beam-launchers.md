# Erlang and Elixir launchers

You can invoke a language tool as a DREAM subcommand, such as `dreamvm mix
test`. To let scripts find the usual command names on `PATH`, install the
compatibility launchers.

## Compatibility command names (`dreamvm link`)

Run `dreamvm link` to install names beside the executable, or pass an
existing directory to install them there.

| Installed name | What it runs |
| --- | --- |
| `erl`, `erlc`, `escript` | Start an Erlang shell or VM, compile a module, or run an Erlang script. |
| `ct_run`, `dialyzer`, `typer` | Run Common Test suites, analyze code with Dialyzer, or infer Erlang type specifications. |
| `run_erl`, `to_erl` | On Unix, start a process behind a detached terminal pipe or attach a console to it. |
| `heart` | Run the external watchdog used by Erlang's `heart` service. |
| `erl_call` | Contact a distributed Erlang node. Available in builds with distribution support. |
| `elixir`, `elixirc`, `iex`, `mix` | Run Elixir code, compile it, open the interactive shell, or invoke a Mix task. |

```console
$ mkdir -p ./bin
$ dreamvm link --list ./bin
$ dreamvm link ./bin
$ PATH="$PWD/bin:$PATH" erl -version
```

With `./bin` on your `PATH`, the name `erl` selects the Erlang launcher in
the same executable that supplied `mix`. On Unix, a plain directory gets
relative symlinks. Repeating the command keeps correct links, and `--force`
can replace a symlink pointing elsewhere. In this directory mode, existing
regular files and directories are preserved. On Windows it creates hard links or copies with
`.exe` suffixes and checks its ownership record before replacing an entry.

For a release with a bundled Erlang runtime, `dreamvm link --release-root
/opt/my_app` installs launchers into its `erts-<version>/bin` directory and
keeps the displaced programs beside them. Add `--list` to preview the
changes, or `--revert` to restore the displaced programs after installation.

## Run the language tools

The language commands run the modules bundled with DREAM.

```console
$ dreamvm erl
1> lists:sum([1, 2, 3]).
6

$ dreamvm elixir -e 'IO.puts(Enum.sum([1, 2, 3]))'
6
```

Both shells just summed the same list on DREAM. Inside a Mix project,
`dreamvm mix test` runs the test suite and `dreamvm iex -S mix` opens a
shell with the project loaded.

In a directory with a `mix.exs`, `dreamvm mix` (and `mix` after `dreamvm link`)
builds and loads the project's Rust crates before the task starts:

- **Which crates:** native libraries using the DREAM SDK or Rustler, discovered through `Cargo.toml`,
  `native/Cargo.toml`, `native/*`, and `crates/*` in the project, its umbrella
  applications, and the dependencies active for `MIX_ENV` and `MIX_TARGET`.
  Symlinked directories, and a `Cargo.toml` that links to a file outside the
  package, are not followed; name such a crate in `[rust] manifest`.
- **SDK source:** a crate may take the SDK by version, or from DREAM's Git
  repository at the revision `dreamvm` was built from. An installed `dreamvm`
  without its Git checkout accepts only a version.
- **Failures:** a crate that fails to build stops the command with exit status
  `1`, and so does a project Mix cannot read. A fetched Git or Hex dependency
  that uses only Rustler is reported and skipped, so tasks that never load its
  NIF still run. A `path:` dependency counts as your own code.
- **Nested Mix:** a `mix` started by the task reuses the loaded crates while
  the project, environment, target, dependencies, and DREAM configuration are
  the same, and prepares its own otherwise.
- **Not prepared:** `--help`, `--version`, `elixir -S mix`, and `iex -S mix`.
  Use `dreamvm dev` for a shell with the crates loaded.

`dreamvm build` links only the crates `[rust]` selects, and warns about a
`dreamvm` crate in another Mix package that the executable will not contain.

Mix accepts `-h`/`--help` and `-v`/`--version`, plus `dreamvm mix help TASK`
(`--search`, `--names`, `--aliases`). `elixir -S mix` and `iex -S mix` use the
same bundled Mix entry point.

Exit status, standard output, and standard error follow the language tool when
they are part of its command-line contract. That includes a standard output
whose reader has gone away, as in `dreamvm erl -noshell -eval '...' | head -1`.
As in `erl`, the first write that fails with `epipe` stops the `user` I/O
server: the logger reports `Writer crashed (epipe)` on stderr, the pending
`io:format/1` raises `terminated`, and later writes to `user` raise `badarg`.
If the failure is not caught, an `-eval` halts the boot with status 1 and
prints `Runtime terminating during boot (...)`, even when standard error is
closed too. Logger lines emitted while that halt is in progress race the halt
in both runtimes and may not appear.

### Key `erl` / `iex` launcher options

| Flag or environment | Behavior on DREAM |
| --- | --- |
| `ERL_OTP29_FLAGS`, `ERL_AFLAGS`, CLI, `ERL_FLAGS`, `ERL_ZFLAGS` | Applied in standard OTP order; `-args_file` and `-extra` preserve source order. Unsupported options fail even when supplied via environment variables. |
| `-config FILE`, `-configfd FD [FD ...]` | Multiple sources merge in command-line order (last value wins). On Unix, `-configfd` reads each inherited descriptor to EOF and closes it. See [OTP application configuration](../configuration.md#otp-application-configuration). |
| `init:get_argument/1`, `get_arguments/0`, `get_plain_arguments/0` | Queries route through the `init` process mailbox (surviving name unregistration via PID). Embedded VMs without OTP `init` read canonical `VmConfig` arguments directly. |
| `-epmd COMMAND`, `-start_epmd false` | On Unix, runs `COMMAND` for named nodes before boot; fails if no EPMD is listening rather than falling back to embedded EPMD. `-start_epmd false` suppresses it while keeping the argument visible to `init`. |
| `-no_epmd -proto_dist PROTOCOL` | Starts an unnamed VM without EPMD while retaining arguments in `init`. Later `net_kernel:start` reports `nodistribution`; statically named nodes fail with an alternative-carrier diagnostic. |
| On-demand `net_kernel:start/1,2` and `stop/0` | Unnamed nodes without `-no_epmd` can start distribution dynamically, stop it cleanly (`net_kernel:stop/0` resets `node()`, `is_alive()`, `nodes()`, and creation; returns `{error, not_found}` when stopped and `{error, not_allowed}` on CLI-named nodes), and restart later. |
| `-sname CHILD -master MASTER` | Relays boot `file_server_2` and `user` I/O through `MASTER` (requires `-name`/`-sname`, matching cookie, and default EPMD or `ERL_DIST_PORT`). |
| `-kernel sync_nodes_optional\|mandatory\|timeout` | Consumed by OTP's `kernel_config` process (last value wins; finite timeout fails on missing mandatory peers; budgets above `4294967295` ms trigger linked timer `timeout_value`). |
| `kernel.epmd_module` / `-epmd_module` | Must resolve to an atom; setting both is an error. On-demand native transport supports `erl_epmd`; custom registrars start under `net_sup` and refuse transport startup with `nodistribution` unless bypassed by `ERL_DIST_PORT`. |
| `-man PAGE` | On Unix, opens installed OTP manual pages from the `man/` tree beside DREAM's installation via host `man`. |
| `-make`, `-compile FILE...`, `-S MOD FUN [ARGS...]` | `-make` compiles from `Emakefile` (ignoring trailing args); `-compile` compiles explicit files; `-S` calls one terminal MFA passing remaining tokens as strings. |
| Interactive TTY and `-remsh` | Local `dreamvm erl` and `dreamvm iex` run OTP `user_drv`/`group` over native `prim_tty` (Ctrl-C BREAK menu, `SIGWINCH`, `SIGTSTP`/`SIGCONT`). `-noshell`, `-noinput`, `run`, and `escript` use the same stack without a terminal; an explicit `-user` option replaces the `user` server. Remote shells (`-remsh`/`--remsh`) work as client or target, including OTP 23+ dynamic hidden client names when `-name`/`-sname` is omitted. |
| `--pipe-to PIPE_DIR LOG_DIR` | On Unix, runs Elixir/IEx behind an OTP-compatible detached FIFO pipe and rotating `erlang.log.N` logs (default 5 generations, 100,000 bytes; tune with `RUN_ERL_LOG_GENERATIONS` and `RUN_ERL_LOG_MAXSIZE`). As with OTP's `run_erl`, a log rotates when the next write would pass the size, and that write lands whole in the new file. |

```console
$ dreamvm erl -make
$ dreamvm erl -compile src/example.erl
$ dreamvm erl --cookie local-dev -- -remsh api@127.0.0.1
$ dreamvm iex --name console@127.0.0.1 --cookie local-dev --remsh api@127.0.0.1
$ dreamvm iex --pipe-to ./run/pipe ./run/log
```

### Bare runtime flags

Any first argument beginning with `-` or `+` (apart from `-h`, `--help`, `-V`,
`--version`, and `--`) runs as `dreamvm erl ...`:

```console
$ dreamvm -noshell -eval 'io:format("~p~n", [node()]), halt().'
```

A VM that `dreamvm run` starts reports `dreamvm` as its `progname`, and
`peer`, `slave`, and Common Test start child nodes by running `progname`
directly with runtime flags; this form keeps those child nodes working. Because unrecognized leading
flags start a VM instead of printing usage, pass an explicit subcommand when
forwarding untrusted arguments.

`+C` time-warp flags (`+C no_time_warp`, `+C single_time_warp`,
`+C multi_time_warp`) are accepted for launcher flag compatibility, while DREAM
currently reports `no_time_warp` from `erlang:system_info(time_warp_mode)` (see
[OTP parity gaps](../otp-parity-gaps.md)). Each VM owns its monotonic clock;
monotonic time starts at `erlang:system_info(start_time)`
(`-576460752000000000` ns) and supports absolute timers up to
`erlang:system_info(end_time)`.

## Startup and caches

On a cache miss, the Erlang and Elixir launchers prepare core boot modules in
parallel, and standard non-distributed runs persist a private (`0700`)
prevalidated boot snapshot under `$XDG_CACHE_HOME/dreamvm/boot-cache/u<uid>/`
(or `$HOME/.cache/dreamvm/boot-cache/u<uid>/`, pruned toward 8 `.snap` files
with best-effort eviction; override directory with `DREAMVM_BOOT_CACHE_DIR`).
A run uses the snapshot only
when its first `-boot` is the stock `start_clean` or `no_dot_erlang` script, as
OTP's `init` picks the first `-boot`. A bare name does not count when a file
named `<name>.boot` exists in the working directory, because OTP reads that file
first. A snapshot file larger than 256 MiB or that is not a regular file is
ignored. Repeat single-expression
`dreamvm elixir -e` commands whose AST compiles cleanly without compile-time
side effects or warnings reuse a private content-addressed `.beam` cache under
`eval-cache/u<uid>/` (pruned toward 128 entries with best-effort eviction).
Set `DREAMVM_NO_BOOT_CACHE=1` or `DREAMVM_NO_EVAL_CACHE=1` to bypass either
cache.
