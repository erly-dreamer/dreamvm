# Interactive Erlang shell -- design

DREAM as the `erl` *client*: a terminal session where the user types
`dream erl` (or equivalent) and gets the same line-edited REPL OTP's
`erl` binary delivers, including the welcome banner, `1+1.`, history
recall (Ctrl-P / Ctrl-N), tab completion of module/function names, and
graceful Ctrl-C / Ctrl-Z / Ctrl-D handling.

Audience: an agent picking up this work in a future session.

## Why this matters

`erl -remsh n@host` (target-side) landed -- see
`docs/process/user-drv-remsh-investigation.md`. What did NOT land is
the symmetric client side: DREAM running its own interactive shell.
Users of a BEAM drop-in expect to type `erl` and get a REPL. Without
this, `dream` is invisible as a development tool -- you can run
daemons and remote-shell into them from OTP, but you cannot drive
DREAM interactively from DREAM itself.

This also unlocks `dreamvm-cli` consumers' Phoenix dev story: `iex
-S mix phx.server` against a DREAM runtime, which is the next loop
target after this lands.

## Current state of the prim_tty surface

The `dispatch_table.rs` registry has exactly one live `prim_tty` BIF:
`isatty/1` (`io_format.rs`). Everything else routes through one of
three failure modes:

1. **`load/0`** -- intercepted in `runtime_code_loading.rs::load_nif`:
   returns `{error, {load, not_supported}}` which `prim_tty:load/0`
   collapses to `ok` via its `case` on `{error,{reload,_}}`. The
   `case_clause` is silently swallowed because the auto-loader runs
   inside `try_intercept_standard_error`. So `load/0` is effectively
   a no-op.

2. **Anything called from `prim_tty.beam` bytecode** (`init/1`,
   `handles/1`, `window_size/1`, `unicode/1`, `is_reader/2`,
   `is_writer/2`, `disable_reader/1`, `enable_reader/1`, the reader
   and writer loops) lowers fine -- those are pure Erlang functions
   in `prim_tty.erl`. They become unreachable in practice because
   their bodies *call the NIF stubs* (`tty_create/1`, `tty_init/2`,
   `read_nif/3`, `write_nif/2`, `tty_window_size/1`, etc.) which
   raise `error:undef` -- no BIF registered, no `nif_start`
   substrate. Result: the first time anything touches `prim_tty:init/1`
   the call stack unwinds with `undef` at the NIF-stub frame.

3. **`user_drv:start/0` therefore crashes immediately** with `undef`
   inside `prim_tty:init/1`. DREAM's current escape hatch is to inject
   `-user dreamvm_user_io` at `init_get_argument_answer` time so
   `user_sup:check_flags/3` never tries to start `user_drv` in the
   first place (`crates/dreamvm-interp/src/lib.rs`,
   `init_get_argument_answer` + `inject_user_kernel_process_arg`).
   `dreamvm_user_io` is a headless io_server that handles
   `{io_request, ..., {put_chars,...}}` and `{get_line,...}` and forwards
   stdout writes / stdin reads to the host directly.

That last point is the substrate fork in the road. For the
interactive shell DREAM does NOT want `dreamvm_user_io` -- it wants
real `user_drv` running with real line editing. So the boot path has
to learn a third mode: **"this DREAM is an interactive shell, start
the real `user_drv` with the real `prim_tty` NIFs and let OTP run."**

## OTP boot flow on the local client side

Annotated trace, starting from `erl` with no `-noshell` / `-noinput`
flag:

```
kernel:start/2 (from user_sup as a child)
  user_sup:init/1
    -> check_flags(...)                       (kernel/src/user_sup.erl)
       sees no -user override and falls through to
       {user_drv, start, []}.

  user_drv:start/0                           (kernel/src/user_drv.erl:132)
    init:get_argument(remsh) -> error
    -> start(#{})

  user_drv:start/1 (map form)                (kernel/src/user_drv.erl:169)
    gen_statem:start({local, user_drv}, ?MODULE, #{}, [])

  user_drv:init/1                            (kernel/src/user_drv.erl:179)
    process_flag(trap_exit, true)
    prim_tty:load() -- loads the NIF table (no-op in DREAM)
    IsTTY = prim_tty:isatty(stdin) andalso prim_tty:isatty(stdout)
    TTYState = prim_tty:init(#{input => raw, output => cooked})
      |
      +--> prim_tty:init/1                  (kernel/src/prim_tty.erl:217)
            tty_create(stdout)              -- NIF, opens an output fd
            setlocale(TTY)                  -- NIF, queries LC_CTYPE
            tty_init(TTY, Options)          -- NIF, applies termios raw mode
            setupterm()                     -- NIF wrap; reads $TERM
            proc_lib:start_link(prim_tty, writer, [...])   -- spawns writer proc
            proc_lib:start_link(prim_tty, reader, [...])   -- spawns reader proc
              |
              +--> tty_select(TTY, ReaderRef) -- NIF, registers select interest
              +--> reader_loop receives {select, TTY, Ref, ready_input}
                   then calls read_nif(TTY, Ref, N) -- NIF, blocking read
                   forwards {Ref, {data, Bytes}} to parent (user_drv)
            update_geometry(State) -- queries tty_window_size
    init_standard_error(TTYState, true)     -- io:setopts({encoding,unicode},...)
    User = start_user()                      -- spawns a kernel `user` process
    handles user_drv messages from now on

  user_drv:init/2 (internal, after TTY is up)
    prim_tty:handles(TTYState) -> #{read := ReaderPid, write := WriterPid}
    init_local_shell(State, {shell, start, [init]})
      |
      +--> group:start(self(), {shell, start, [init]}, [{dumb, false}])
            -- spawns the local group process. The group is the io_server
               that receives {io_request, From, ReplyAs, Req} messages
               from the shell (its child) and forwards put_chars to
               user_drv via {user_drv, write, ...} messages, and
               get_line by waiting on data from the reader.

      Then shell:start/0 spawns inside that group; its GL is the group
      pid. The shell loop reads with io:get_line/1 (-> {get_line,...}
      to its GL -> group asks reader -> reader's read_nif returns
      bytes -> group sends {io_reply, ReplyAs, Line} -> shell evaluates
      Line and prints the result via io:format -> ... -> writer -> stdout.
```

The whole REPL is six processes talking io_requests and select
notifications: user_drv (the gen_statem driving the keyboard), one
prim_tty reader, one prim_tty writer, one group per shell session,
one shell, and one `user` process (the fallback io_server). All but
the NIF calls are pure Erlang and lower into IR fine; DREAM has to
provide the NIF surface and the boot wiring to not inject `-user
dreamvm_user_io`.

## The NIF surface DREAM has to ship

These are the `-nifs(...)` entries in
`~/github/erlang/otp/lib/kernel/src/prim_tty.erl` lines 123-128, and
the matching `nif_funcs[]` table in
`~/github/erlang/otp/erts/emulator/nifs/common/prim_tty_nif.c` lines
153-176. Listed in priority order for an interactive shell:

| NIF (prim_tty)        | Phase | What it does                              | OTP file:line                       |
|-----------------------|-------|-------------------------------------------|--------------------------------------|
| `isatty/1`            | DONE  | POSIX `isatty(fd)`                        | `prim_tty_nif.c:257`                |
| `tty_create/1`        | 1     | Open output fd as a TTY handle resource   | `prim_tty_nif.c:tty_create_nif`     |
| `tty_init/2`          | 1     | `tcgetattr`, save, `tcsetattr` raw mode   | `prim_tty_nif.c:tty_init_nif`       |
| `tty_window_size/1`   | 1     | `ioctl(TIOCGWINSZ)`                       | `prim_tty_nif.c:tty_window_size_nif`|
| `tty_encoding/1`      | 1     | Return `utf8 \| latin1`                   | `prim_tty_nif.c:tty_encoding_nif`   |
| `setlocale/1`         | 1     | `setlocale(LC_CTYPE,"")` and report UTF-8 | `prim_tty_nif.c:setlocale_nif`      |
| `tty_select/2`        | 1     | Register fd with a select notifier        | `prim_tty_nif.c:tty_select_nif`     |
| `tty_is_open/2`       | 1     | Test if fd is still open                  | `prim_tty_nif.c:tty_is_open`        |
| `write_nif/2`         | 1     | `write(2)` an iovec to the tty            | `prim_tty_nif.c:tty_write_nif`      |
| `read_nif/3`          | 1     | `read(2)` up to N bytes; non-blocking     | `prim_tty_nif.c:tty_read_nif`       |
| `sizeof_wchar/0`      | 1     | Return the C `wchar_t` byte width         | `prim_tty_nif.c:sizeof_wchar_nif`   |
| `isprint/1`           | 1     | POSIX `isprint(cp)`                       | `prim_tty_nif.c:isprint_nif`        |
| `wcwidth/1`           | 1     | `wcwidth(wc)` -- single grapheme columns  | `prim_tty_nif.c:wcwidth_nif`        |
| `wcswidth/1`          | 1     | `wcswidth(ws)` -- string columns          | `prim_tty_nif.c:wcswidth_nif`       |
| `setupterm_nif/0`     | 2     | `setupterm(NULL,1,&err)` via `tinfo`      | `prim_tty_nif.c:tty_setupterm_nif`  |
| `tigetnum_nif/1`      | 2     | `tigetnum(name)`                          | `prim_tty_nif.c:tty_tigetnum_nif`   |
| `tigetflag_nif/1`     | 2     | `tigetflag(name)`                         | `prim_tty_nif.c:tty_tigetflag_nif`  |
| `tigetstr_nif/1`      | 2     | `tigetstr(name)`                          | `prim_tty_nif.c:tty_tigetstr_nif`   |
| `tputs_nif/2`         | 2     | `tputs(str, count, putc)`                 | `prim_tty_nif.c:tty_tputs_nif`      |
| `tinfo_nif/0`         | 2     | Bulk terminfo strings as a map            | `prim_tty_nif.c:tty_tinfo_nif`      |

The terminfo NIFs (`setupterm`, `tigetnum`, `tigetflag`, `tigetstr`,
`tputs`, `tinfo`) gate **fancy** line editing: cursor moves, colour,
clear-line. The non-terminfo NIFs (Phase 1) are enough to get a
working dumb-mode REPL where the user types, hits enter, and the
shell evaluates and prints.

## Rust implementation strategy

### Crate placement

All Phase 1 + Phase 2 NIFs land in
`crates/dreamvm-bif-erlang/src/prim_tty.rs`. The `prim_tty` shim is
small enough to fit in one file and pulls only `rustix` (already in
the workspace) plus optionally `tokio::io::unix::AsyncFd` (already a
dep) for the async reader. The terminfo NIFs (Phase 2) need a
`terminfo` or `ncurses` crate -- decision deferred to Phase 2.

`prim_tty` is added to the `module` allow-list in
`crates/dreamvm-bif-erlang/tests/dispatch_table.rs` line 243 -- already
listed; the new BIFs slot in without test changes there.

### ShellState resource

A `Repr::Resource` holding:

```rust
pub struct ShellState {
    fd_out: BorrowedFd<'static>,   // stdout or the explicit output fd
    fd_in:  BorrowedFd<'static>,   // stdin
    saved_termios: Mutex<Option<Termios>>,  // captured at tty_init
    raw_active: AtomicBool,
    reader_pid: Mutex<Option<Pid>>,
    writer_pid: Mutex<Option<Pid>>,
}
```

`tty_create/1` allocates and stashes the fds; `tty_init/2` snapshots
the existing termios into `saved_termios`, then applies raw mode via
`rustix::termios::tcsetattr(fd, TCSANOW, &raw_termios)`. `tty_is_open`
checks the raw-mode flag plus `rustix::termios::tcgetattr` round-trip
(returns `EBADF` cheaply if the fd is closed).

Drop on `ShellState` restores the saved termios -- this is the
critical resilience invariant. If DREAM crashes the user must not be
left with a half-raw terminal. See ADR 0009 / resilience.md.

### Raw mode termios changes

Per `prim_tty_nif.c::tty_init_nif`:

```
tcgetattr(fd, &saved)
new = saved
cfmakeraw(&new)              // disable ICANON, ECHO, ISIG, etc.
new.c_oflag |= OPOST         // re-enable output processing
new.c_cc[VMIN]  = 1
new.c_cc[VTIME] = 0
tcsetattr(fd, TCSADRAIN, &new)
```

In `rustix::termios` terms: `tcgetattr`, then mutate the
`Termios` struct's `local_modes`, `input_modes`, `output_modes`,
`control_modes`, and `special_codes`, then `tcsetattr` with
`OptionalActions::Drain`.

### Stdin: select watcher + non-blocking read (shipped shape)

`read_nif(TTY, Ref, N)` must NOT block the scheduler. The shipped
shape mirrors the C NIF exactly (an earlier draft used a
`BifReturn::Trap` future that awaited readability inside `read_nif`;
that blocked the reader process from handling `disable`/`stop`
messages and was replaced):

- `tty_select(TTY, Ref)` arms a ONE-SHOT readability watcher: a
  tokio task awaiting `AsyncFd::readable()` on `fd_in` that delivers
  `{select, TTY, Ref, ready_input}` to the calling (reader) process
  via `inet_async_inbox` -- the `enif_select(ERL_NIF_SELECT_READ)`
  equivalent.
- `read_nif(TTY, Ref, N)` performs ONE synchronous non-blocking
  `read(2)` (the fd is `O_NONBLOCK` from `tty_init/2`): `{ok, Bin}`
  on data, `{ok, <<>>}` on EAGAIN/EINTR, `{error, closed}` on
  EOF/EIO. On the `{ok, _}` paths it re-arms the watcher before
  returning, matching `prim_tty_nif.c`'s fall-through `enif_select`.
  `prim_tty.erl` `reader_loop/2` then waits for the next select
  wake-up.

`fd_in` is the raw stdin fd (typically 0), resolved to a safe
`BorrowedFd<'static>` via `rustix::stdio` (the crate forbids
`unsafe`).

### Synchronous fd ops

`write_nif/2`, `tty_window_size/1`, `tty_encoding/1`, `setlocale/1`,
`tty_create/1`, `tty_init/2`, `tty_is_open/2`, `isprint/1`,
`wcwidth/1`, `wcswidth/1`, `sizeof_wchar/0` are all fast syscalls or
pure computation -- they run synchronously in the BIF body and
return `Ok(Term::...)`. None of them can starve the scheduler.

`write_nif/2` to a tty CAN block under flow control (tty driver
buffer full), but for stdout in normal use this is microseconds. If
we observe blocking under load, lift `write_nif` to a trap-future
backed by `AsyncFd` too. Phase 1 ships synchronous.

### TIOCGWINSZ

`rustix::termios::tcgetwinsize(fd)` returns a `Winsize` struct with
`ws_row` and `ws_col`. Wrap as `{ok, {Cols, Rows}}`. On non-tty fds
it returns `Errno::NOTTY` which maps to `{error, enotsup}`, matching
the OTP NIF.

### Signal handling -- Ctrl-Z / SIGTSTP / SIGCONT

`prim_tty` historically caught SIGCONT in the NIF and restored raw
mode; this moved to `prim_tty_sighandler.erl` post-OTP-26, which is
a `gen_event` handler attached to `erl_signal_server`. So the SIGCONT
handling is pure Erlang -- but it relies on the underlying termios
being re-applied via a fresh `tty_init` after SIGCONT fires.

DREAM has `erl_signal_server` (see `crates/dreamvm-bif-erlang/src/erts_internal.rs`
for the signal wiring). The `prim_tty_sighandler` module compiles
fine from OTP source against DREAM's BIF surface, so all that's
needed is to make sure SIGTSTP/SIGCONT propagate to `erl_signal_server`.
This is currently the case for SIGINT (DREAM intercepts and forwards
to `erl_signal_server`); the SIGTSTP/SIGCONT path needs auditing as
part of Phase 1.

The ShellState `Drop` *also* restores termios -- so even if the
signal handler is broken, an unclean exit cooks the tty back.

### Pseudoterminal-based test harness

Phase 1 ships unit tests that exercise the NIFs against a real PTY:

```rust
use rustix::pty::{openpt, grantpt, unlockpt, ptsname, OpenptFlags};

fn make_pty_pair() -> (OwnedFd, OwnedFd) {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave_name = ptsname(&master, vec![]).unwrap();
    let slave = rustix::fs::open(&slave_name, ..., ...).unwrap();
    (master, slave)
}
```

Tests then drive `tty_create` / `tty_init` against the slave fd,
write bytes into the master, and assert `read_nif` returns them
through DREAM's async path. The window-size test calls `tty_window_size`
after `ioctl(TIOCSWINSZ)` from the master. These tests run headless
in CI -- a real terminal is not required.

## Phasing

### Phase 1: core NIF surface + ShellState resource

Lands in `crates/dreamvm-bif-erlang/src/prim_tty.rs`:

- `ShellState` resource with termios save/restore on Drop.
- `tty_create/1`, `tty_init/2`, `tty_is_open/2`, `tty_window_size/1`,
  `tty_encoding/1`, `setlocale/1`, `tty_select/2`, `sizeof_wchar/0`,
  `isprint/1`, `wcwidth/1`, `wcswidth/1`, `write_nif/2`, `read_nif/3`
  as registered BIFs.
- Terminfo NIFs (`setupterm_nif`, `tigetnum_nif`, `tigetflag_nif`,
  `tigetstr_nif`, `tputs_nif`, `tinfo_nif`) are explicit
  `not_supported` stubs returning the OTP-spec error so dumb-mode
  fallback kicks in.
- PTY-based unit tests for read, write, window_size, raw-mode
  toggle, and Drop-restore.

DoD: a smoke test that constructs a `prim_tty:init/1` via the BIFs
and gets back a `#state{}` record with non-nil reader/writer pids
does not raise `undef`. (The shell does not yet boot end-to-end -- 
Phase 2 connects the wiring.)

### Phase 2: terminfo NIFs + boot-flow lift

- Pull in a terminfo crate. **Decision: `terminfo = "0.9"`** (pure
  Rust; reads the same compiled binary entries `/usr/share/terminfo/
  x/xterm-256color` that ncurses reads). Picked over `term` (less
  coverage of named-capability lookup) and `ncurses-sys` (C link
  dep). Implement the six terminfo NIFs (`setupterm_nif`,
  `tigetnum_nif`, `tigetflag_nif`, `tigetstr_nif`, `tinfo_nif`,
  `tputs_nif`) via a process-wide `OnceLock<Option<Database>>`.
- Modify `init_get_argument_answer` in `crates/dreamvm-interp/src/lib.rs`
  to NOT inject `-user dreamvm_user_io` when an "interactive shell"
  signal is on. The signal is a process-startup flag set by
  `dreamvm-cli erl` (Phase 3) and stored in a static/`OnceCell`.
  When set, `init_get_argument_answer` returns `error` for `user`
  so `user_sup` falls through to `{user_drv, start, []}`.
- Verify `kernel:start/2` runs to completion with the real
  `user_drv` and the shell process is spawned. Use a tracer
  to confirm the process tree.

DoD: spawning `dream` with the interactive flag boots OTP all the
way to the shell prompt being printed (but stdin is not yet wired
to the host terminal; the user cannot type).

### Phase 3: dream erl CLI subcommand

- Add a `dreamvm-cli erl` (or repurpose the `daemon` command with a
  `--shell` flag) that:
  - Sets the interactive-shell flag *before* dispatching boot.
  - Configures the host runtime to leave stdin in blocking mode --
    actually the opposite: tokio's AsyncFd needs O_NONBLOCK on the
    fd, set during `tty_init`.
  - Does NOT detach from the controlling terminal (no `setsid` /
    daemonize step that the `daemon` command does).
  - On Ctrl-C: forwards SIGINT to `erl_signal_server` (already
    wired via the signal substrate).
  - On exit: restores termios via `ShellState::drop`.

DoD: `dream erl` opens, `1+1.` evaluates to `2`, `q().` cleanly
restores the terminal.

### Phase 4: integration smoke test

A `crates/dreamvm/tests/interactive_shell_smoke.rs` test that:

- Forks `dream erl` with a PTY (using `rustix::pty`).
- Writes `1+1.\n` to the master.
- Reads master output, asserts it contains "2" within 2 seconds.
- Sends Ctrl-D (`\x04`) and asserts the process exits cleanly.

Also adds a `just smoke-shell` recipe.

### Phase 5: polish

- Tab completion (calls into `code:all_loaded/0`, `Module:module_info/0`).
- History persistence (`group_history` already does this; verify it
  writes to `~/.dream_history` or wherever the OTP convention puts
  it).
- ANSI colour for prompt (terminfo gate).
- `dump_history`, `up`, `down` arrow chord handling -- all are
  Erlang-side and should "just work" once the NIF surface is in.

## Open questions

1. **Terminfo crate choice.** Resolved: `terminfo = "0.9"`. `db.raw(name)`
   covers the OTP NIF's short-cap-name surface (`tigetnum("co")`,
   `tigetflag("xn")`, `tigetstr("clear")`); the `Expand` trait covers
   `tparm`-equivalent expansion for `tputs_nif`. `tinfo_nif/0` returns
   structurally-valid empty lists because no boot-path consumer parses
   its contents (only the documented `io_ansi:tinfo/0` example).

2. **Should `tty_create/1` accept anything other than `stdout`?**
   OTP's NIF accepts any open output fd plus the atoms `stdin /
   stdout / stderr`. DREAM only needs `stdout` for the interactive
   shell. Going beyond complicates the `ShellState` resource
   (multiple fd ownership). Decision: Phase 1 accepts the three atoms
   only; any other fd-like input returns `{error, enotsup}`.

3. **Multiple shells in one DREAM process.** OTP supports `^G` job
   control to spawn a new shell. The current `user_drv`
   already wires this via the `groups` field. DREAM should inherit
   this for free -- but the ShellState resource is created once at
   boot, and the `tty_create` happens once. Need to verify the OTP
   code path does not try to `tty_create` again under job control.
   Pending Phase 1 trace.

4. **Stdin O_NONBLOCK + child processes.** DREAM's interactive shell
   sets O_NONBLOCK on fd 0. If the shell spawns a port that inherits
   fd 0, the port's reads will see EAGAIN. Per OTP this is handled
   by `prim_tty:disable_reader/1` which stops the reader process
   before port_open. DREAM inherits this behaviour as long as
   `disable_reader/1` is reachable -- it is (pure Erlang). Verify
   in Phase 1 PTY tests.

5. **Windows.** DREAM's roadmap doesn't promise Windows for v0.6, but
   the C NIF has a substantial Windows branch (console mode via
   `SetConsoleMode`). Phase 1 ships Linux+macOS only; Windows is a
   v0.7+ item. The Cargo feature gating story will be: this whole
   module behind `#[cfg(unix)]` until Windows TTY is on the roadmap.

6. **Trap-future cancellation.** If a process awaiting `read_nif` is
   killed mid-await, the AsyncFd registration must be dropped. tokio
   handles this automatically when the future is dropped. Verify
   under DREAM's trap-cancellation contract -- if there's a known
   bug where dropped futures leak the AsyncFd registration, this
   needs a fix in the scheduler before Phase 1 ships.

## OTP source citations

All references verified at the pinned OTP version (`mise.toml`):

- `lib/kernel/src/user_drv.erl` -- start/0 :132, init/1 :179,
  init_remote_shell/3 :275, start_user/0 :379.
- `lib/kernel/src/prim_tty.erl` -- init/1 :217, init_term/1 :245,
  reader/1 :436, reader_loop/2 :450, reader_read/2 :480,
  writer/1 :535, writer_loop/2 :542, window_size/1 :206,
  handles/1 :353, is_reader/2 :361, is_writer/2 :367,
  unicode/1 :378, disable_reader/1 :407, enable_reader/1 :411.
- `lib/kernel/src/prim_tty_sighandler.erl` -- SIGCONT / SIGWINCH
  handling moved out of the NIF.
- `erts/emulator/nifs/common/prim_tty_nif.c` -- nif_funcs[] table
  :153-176, isatty_nif :257, tty_init_nif (search), tty_write_nif
  :354, tty_read_nif :429.
- `lib/kernel/src/group.erl` -- handle_info io_request clause,
  putc_request/3, io_reply/3.
- `lib/stdlib/src/shell.erl` -- start/0, server_loop/3, eval_loop/3.

Pinned OTP version: see `mise.toml`.
