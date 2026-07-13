# Interactive I/O and remote shells

This note records the current user-I/O and remote-shell boundary. A composition
may run without a terminal, use DREAM's
interactive CLI stack, or provide its own Rust-side command or graphical
surface.

## Local interactive shells

`dream erl` and `dream iex` run OTP's real `user_drv`, `group`, line editor, and
shell modules over DREAM's native `prim_tty` NIF surface. The implementation
covers terminal setup and restoration, readiness notifications, input and
output, window geometry, character widths, terminfo expansion, Ctrl-C handling,
SIGWINCH, and SIGTSTP/SIGCONT.

The CLI's non-interactive modes take a different route. They register the
`dreamvm_user_io` io_server for `user` and `standard_error`, allowing normal
`io_request` traffic without requiring a controlling TTY. That is a deliberate
no-TTY mode, not a property of the VM.

The maintained PTY differential tests under `crates/dreamvm-cli/tests/` cover
Erlang line editing, IEx prompts and completion, the BREAK menu, terminal
resize, and job control. `docs/design/interactive-erl-shell.md` describes the
implementation in detail.

## DREAM as a remsh target

A named DREAM node is a supported target for an OTP client:

```text
erl -name client@host -remsh dream@host
```

The target provides the registered `user` process and the synchronous
group-leader I/O protocol needed by the remote shell. The real-PTY integration
test `dream_remsh_target_pty.rs` proves prompt startup, evaluation, and history
recall with the pinned OTP `erl` client connected to a DREAM node.

## DREAM as a remsh client

`dream erl -remsh node@host` is not currently claimed as supported. The CLI
passes the remsh argument through, and the local `user_drv`/`prim_tty`/`group`
stack that an earlier investigation considered missing now exists. However, the
repository has no end-to-end PTY differential test with DREAM in the client
role. This is a verification and possible integration gap, not an architectural
impossibility. The backlog owns the test needed to decide its actual status.

## Relevant implementation

- `crates/dreamvm-bif-erlang/src/prim_tty.rs` implements the terminal NIFs.
- `crates/dreamvm-sched/sources/dreamvm_user_io.erl` implements no-TTY user I/O.
- `crates/dreamvm-interp/src/lib.rs` selects the configured user-I/O path.
- `crates/dreamvm-cli/tests/dream_remsh_target_pty.rs` proves target-side remsh.
- `crates/dreamvm-cli/tests/dream_erl_lineedit_diff.rs` and the IEx PTY tests
  prove the local interactive stack.

OTP behavior is defined by `user_sup.erl`, `user_drv.erl`, `group.erl`,
`prim_tty.erl`, and `io.erl` in the pinned OTP source tree.
