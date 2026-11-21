# Interactive I/O and remote shells

Status: Current.

DREAM supports three user-I/O shapes:

- local terminal sessions through `dreamvm erl` and `dreamvm iex`;
- non-interactive programs with ordinary BEAM `io_request` traffic; and
- remote shells, with DREAM acting as either the client or the target.

The VM itself does not require a terminal. These are composition choices made
by the launcher or by an embedding Rust application.

## Local interactive shells

`dreamvm erl` and `dreamvm iex` run OTP's real `user_drv`, `group`, line editor,
and shell modules over DREAM's native `prim_tty` NIF surface. The Rust side
implements terminal setup and restoration, readiness notifications, input and
output, window geometry, character widths, terminfo expansion, Ctrl-C,
SIGWINCH, and SIGTSTP/SIGCONT.

Interactive boots deliberately leave `init:get_argument(user)` unset. OTP's
`user_sup` then chooses its normal `{user_drv, start, []}` child and the rest of
the shell stack remains ordinary OTP code.

The maintained PTY differentials in `crates/dreamvm-cli/tests/` cover Erlang
line editing, IEx prompts and completion, the BREAK menu, terminal resize, job
control, and terminal restoration. They compare DREAM with the language tools
pinned in `mise.toml`.

## Non-interactive I/O

Commands without a controlling terminal register `dreamvm_user_io` as the
`user` and `standard_error` I/O servers. It handles the synchronous group
leader protocol and routes output to the host without starting `prim_tty` or a
line editor.

The launcher selects this path by exposing `-user dreamvm_user_io` through
`init:get_argument/1` and `init:get_arguments/0`. An explicit `-user` option
still wins. This is a no-TTY boot policy, not a limitation of `Vm` or the
scheduler.

## DREAM as a remote-shell target

A named DREAM node accepts an OTP client in the usual form:

```text
erl -name client@host -remsh dreamvm@host
```

This example deliberately uses the stock OTP `erl` launcher: it demonstrates
that DREAM is a compatible remote-shell target. Use `dreamvm erl` instead when
the client should also run on DREAM, as shown in the next section.

The target provides the registered `user` process and synchronous group-leader
I/O protocol used by the remote shell. The real-PTY integration test
`dream_remsh_target_pty.rs` proves prompt startup, evaluation, and history
recall with the pinned OTP `erl` client.

## DREAM as a remote-shell client

DREAM can also connect to an existing node:

```text
dreamvm erl -setcookie COOKIE -remsh node@host
```

The client boots `user_drv` without a local shell, starts native distribution,
and only then asks `user_drv` to start the remote shell. When neither `-name`
nor `-sname` is present, the target assigns a hidden dynamic name during the
distribution handshake, matching OTP 23 and later. Supply `-name` or `-sname`
only when the client needs a stable identity of its own. The ordering is
important: `net_kernel:connect_node/1` cannot complete while the synchronous
boot executor owns the scheduler. DREAM advertises `DFLAG_UNICODE_IO`, so the
target keeps the modern encoded I/O protocol instead of falling back to the
pre-R16 tuple forms.

IEx uses the same deferred handoff through its own startup protocol. The
launcher starts with `-user elixir`; `iex:shell/0` reads `--remsh` from the
plain arguments and constructs a local synchronization callback. DREAM keeps
that callback intact and starts it once distribution can service the dial.

During the handoff, OTP calls `net_kernel:set_net_ticktime/1` with the target's
interval. DREAM returns OTP's `unchanged` result when the requested interval is
already active. Changing the interval remains unsupported until live
connections can be retimed safely.

The Erlang and IEx PTY differentials run DREAM and the pinned language client
against the same pinned target. They check the prompt, confirm `node()` runs on
the target, evaluate an expression, and recall it from shell history.

## Implementation map

- `crates/dreamvm-bif-erlang/src/prim_tty.rs` implements the terminal NIFs.
- `crates/dreamvm-core-exec/sources/dreamvm_user_io.erl` implements no-TTY I/O.
- `crates/dreamvm-interp/src/lib.rs` exposes the selected user process through
  OTP's `init` argument interface.
- `crates/dreamvm-cli/src/daemon_cmd.rs` and `daemon_cmd/init_args.rs`
  coordinate interactive boot and the deferred remote-shell handoff.
- `crates/dreamvm-cli/tests/dream_remsh_target_pty.rs` covers both Erlang
  remote-shell roles.
- `crates/dreamvm-cli/tests/dream_iex_remsh_pty.rs` compares DREAM and IEx as
  clients of the same Elixir target.

The reference behavior lives in the pinned OTP sources for `user_sup.erl`,
`user_drv.erl`, `group.erl`, `prim_tty.erl`, and `io.erl`.
