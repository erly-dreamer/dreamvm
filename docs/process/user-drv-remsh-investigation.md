# user_drv / group / io_server stack -- remsh feasibility investigation

<!-- STATUS: RESOLVED (all 4 phases landed) -->
<!-- Phase A (dreamvm_user_io): CLOSED -- "sched(user_io): Phase A -- register
     dreamvm_user_io as `user` at boot".
     Phase B (synchronous io_request): CLOSED -- "bif(io_format): Phase B --
     synchronous io_request round-trip".
     Phase C (io:get_line/get_chars): CLOSED -- "bif: io:get_line/{1,2} +
     io:get_chars/{2,3} -- Phase C input BIFs".
     Phase D (-remsh CLI flag): CLOSED -- "feat(cli): wire -remsh passthrough
     for Phase D target-node support".
     The summary table at the bottom of this doc was updated in-place (all
     four rows say LANDED). Client role (DREAM as the remsh client) remains
     out of scope. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (all 4 phases landed)**

All four phases are confirmed closed. The summary table at the bottom of
this doc reflects this (all rows say LANDED). `erl -remsh dream@host`
from an OTP client to a DREAM target node is fully functional for input
and output. Client role (DREAM as the connecting `erl` client) remains
out of scope as documented. This investigation is complete.

---

Backlog entry: "user_drv + group + io_server stack for remsh" (Cluster ops section).
Date: 2026-06-06.

## Motivation

`erl -remsh n@host` is the single highest daily-ops pain point. An operator
targeting a live DREAM node gets either a hang or a crash because DREAM
suppresses `user_drv` at boot (`nouser` flag injected by the interpreter's
`init_get_argument_answer`). No `user` process is registered, so the remsh
client's distribution channel has nothing to route io_requests to.

## What exists today

### io:format group-leader routing (landed, v0.5)

`crates/dreamvm-bif-erlang/src/io_format.rs` classifies each `io:format` /
`io:fwrite` / `io:put_chars` call against the caller's group leader (GL):

- **Fast path** (no explicit GL, or GL == self): write directly to host
  stdout. Covers every headless daemon process.
- **Custom GL path**: when the caller has a non-self GL, DREAM builds and
  delivers `{io_request, From, From, {put_chars, unicode, Chars}}` to the GL
  pid via `deliver_send`, which handles remote pids through the distribution
  router. Best-effort: DREAM does not block for `{io_reply, ...}`.

`io:setopts` / `io:getopts` are intercepted per-process (no real io_server
round-trip yet). `prim_tty:isatty/1` is a real NIF shim backed by
`std::io::IsTerminal`.

### user_drv suppression

`crates/dreamvm-interp/src/lib.rs` (`init_get_argument_answer`) returns
`{ok, [["nouser"]]}` for the `user` init-arg. OTP's `user_sup.erl::get_user/1`
sees `nouser` and returns the atom `nouser`; `user_sup:init/1` returns `ignore`
and the supervisor bridge exits normally. Result: no `user` process registered,
no `user_drv` process started. DREAM runs fully headless.

### prim_tty

`prim_tty:load/0` is handled in
`crates/dreamvm-interp/src/dispatch/runtime_code_loading.rs` (returns `ok`
without crashing). `prim_tty:isatty/1` is a live BIF. The rest of the
`prim_tty` surface (`init/1`, `handles/1`, `handle_request/2`, `write/3`,
`read/1`, `unicode/1`, `window_size/1`, `is_reader/2`, `is_writer/2`,
`disable_reader/1`, `enable_reader/1`) is not implemented; any call to those
from `user_drv.beam` would fail with `undef`.

## What remsh actually requires

### OTP flow for `erl -remsh n@host`

1. **Local node** (`erl` client) starts with `init:get_argument(remsh) ->
   {ok, [["n@host"]]}`. `user_sup.erl::check_flags/3` sees no `-nouser` /
   `-noshell` override and falls through to the default `{user_drv, start, []}`.
   `user_drv:start/0` fires.

2. **`user_drv:start/0`** sees the `-remsh` init-arg and calls
   `start(#{ initial_shell => {remote, "n@host"} })`, starting itself as a
   `gen_statem` registered as `user_drv`.

3. **`user_drv`** calls `init_remote_shell/3`:
   - Starts distribution (`net_kernel:start/1`) if not already running.
   - `net_kernel:connect_node(RemoteNode)`.
   - `erpc:call(RemoteNode, code, ensure_loaded, [shell])`.
   - `erpc:call(RemoteNode, erlang, system_info, [system_version])` for the
     banner.
   - `group:start(self(), {RemoteNode, shell, start, []}, [...])` -- starts a
     local `group` gen_statem that proxies the remote shell.

4. **Local `group`** (in xterm mode, since tty is live):
   - `start_shell({RemoteNode, shell, start, []})` -> calls
     `start_shell_mfa(erpc, call, [RemoteNode, shell, start, []])`.
   - That `erpc:call` lands on the **target node** and spawns
     `shell:start/0` there, with the **local group process as its group leader**
     (set by `group_leader(self(), self())` before the erpc call, then the
     spawned shell inherits it via the remote spawn).

5. **Target node** (`n@host`, i.e. DREAM): the remote `shell` process runs on
   the DREAM node. Every `io:format` / `io:get_line` call from the shell routes
   to its group leader -- which is the **local `group` pid** on the erl client.
   Those are cross-node `io_request` messages over the distribution channel.
   The DREAM node delivers them to the client's `group` process, which handles
   `{io_request, From, ReplyAs, {put_chars, unicode, Chars}}` in its `handle_info`
   clause and writes to the local tty.

6. **`user` process on target node**: the `erpc:call` that spawns the remote
   shell needs `user_sup` to have started `user_drv`, which registers the
   `user` process. OTP's `user` (registered as `user`) is the fallback
   io_server for processes whose group leader has died or is undefined.
   Critically, `user` also receives the `{io_reply, ...}` ACK from the local
   client's `group` and forwards it to the original requester.

### What DREAM is missing

#### Gap 1: no `user` process registered on the target node

DREAM injects `nouser` so `user_sup` skips `user_drv:start/0`. The `user`
name is never registered. Any code on the remote node that calls
`whereis(user)` gets `undefined`. In OTP, `user` is the catch-all io_server
fallback; its absence means io_requests from newly spawned remote shell
processes that haven't had a GL set have nowhere to go.

Minimum fix: a lightweight DREAM-native process that registers as `user` and
speaks the io_server protocol -- specifically the output side
(`{io_request, From, ReplyAs, {put_chars, ...}}`) and the basic setopts/getopts
shape. The `group.erl::putc_request` path shows the exact message shapes.

#### Gap 2: `user_drv.beam` cannot be autoloaded

`user_drv.erl` uses `prim_tty:init/1`, `prim_tty:handles/1`, and related NIF
surface that DREAM does not implement. The existing note in
`crates/dreamvm-interp/src/lib.rs` at line ~2304 mentions that `user_drv.beam`
uses opcode 139 (`bs_skip_utf8`) -- but more fundamentally, even if the
opcode gap were filled, `prim_tty:init/1` would raise `undef`. The full OTP
`user_drv` is a TTY controller; DREAM is headless.

For remsh, the target node never needs a TTY controller. The client node
(`erl`) already has one. The target only needs:
- The `user` registered process (io_server for fallback output).
- Nothing else from `user_drv` -- the shell's io_requests go back to the
  client's `group` via the GL, not through a local `user_drv`.

#### Gap 3: synchronous io_request round-trip not wired

The current best-effort `{io_request, ...}` delivery in `io_format.rs` does
not wait for `{io_reply, ...}`. OTP's `io.erl::execute_request/3` blocks until
the GL replies. For headless output (daemon logs) this is fine. For an
interactive shell, missing the reply means the shell process never unblocks
after a `get_line` -- and get_line is the heartbeat of the REPL.

Wiring the synchronous round-trip requires `BifReturn::Trap(future)` in the
io_format BIFs. That is a separate chunk. See the io_format.rs module
docstring for the known-divergence note.

#### Gap 4: io:get_line / io:get_chars not implemented

The shell's REPL loop calls `io:get_line/1` to read user input. DREAM has no
implementation. This goes through `io:request -> execute_request -> {io_request,
..., {get_line, unicode, Prompt}}` to the group leader, which handles it in
`group.erl::server(info, {io_request, ...}, ...)`. Since the group leader is
the client's `group` process (on the erl side), DREAM doesn't need to implement
`get_line` itself for the remsh case -- the message goes to the client. But
DREAM must be able to _send_ that io_request cross-node and then block until
the reply arrives. That blocks on Gap 3 (synchronous io_request).

## Scope estimate

**Medium** -- not small, but well-bounded.

### Phase A: minimal `user` process (target node side)

A DREAM-native Erlang process (shipped as `.beam` bytecode, loaded at boot)
that:
- Registers as `user`.
- Handles `{io_request, From, ReplyAs, {put_chars, unicode, Chars}}` by
  writing to stdout and replying `{io_reply, ReplyAs, ok}`.
- Handles `setopts` / `getopts` io_requests with a stored proplist.
- Ignores unknown requests (or replies `{error, request}`).

This is ~50 lines of pure Erlang. No Rust changes. The stub in this
investigation (`crates/dreamvm-sched/sources/dreamvm_user_io.erl`) is the
skeleton.

**Prerequisite on DREAM side:** the boot sequence must stop injecting
`nouser` and instead start this process as the `user` kernel process. That
requires a small change to `init_get_argument_answer` in `lib.rs`: remove the
`nouser` default and wire a `kernel_process`-style start of `dreamvm_user_io`
in the boot script or via the boot driver. Alternatively, register it from
Rust startup before OTP boot runs. Either way this is a ~20-line Rust change.

### Phase B: synchronous io_request round-trip

Change `io:format` and `io:put_chars` BIFs to block for `{io_reply, ...}` when
the device is a live remote GL. This is `BifReturn::Trap(future)` plumbing --
a medium-difficulty Rust chunk, gated on the trap/future mechanism being stable
for BIF bodies (it is, per the codebase).

### Phase C: io:get_line / io:get_chars

Wire `io:get_line`, `io:get_chars`, and `io:get_until` as BIFs that send
`{io_request, ..., {get_line | get_chars | get_until, ...}}` to the GL and
trap-wait for the reply. ~100 lines of Rust per BIF form. These are the input
half of the io_server protocol; Phase B's trap infrastructure applies directly.

### Phase D: -remsh CLI flag parsing + distribution auto-start

**LANDED.** The target-node side is fully wired:

- Distribution starts automatically when `-name`/`-sname` is configured,
  which is the standard way to run `dreamvm-cli daemon` as a named node.
- `dreamvm_user_io` registers as `user` at boot via the Phase A wiring in
  `init_get_argument_answer` (`dreamvm-interp/src/lib.rs`): the `user`
  init-arg returns `{ok, [["dreamvm_user_io"]]}` so `user_sup:check_flags/3`
  starts it automatically.
- `-remsh n@host` in `erl_flags` (or a `vm.args` file) flows through to
  `init_args` unchanged via `configure_init_args`, so
  `init:get_argument(remsh)` answers `{ok, [["n@host"]]}` on the target.
- The `DaemonArgs::erl_flags` doc in `daemon_cmd.rs` explicitly notes the
  remsh-target behaviour and the client-role limitation.
- A unit test in `daemon_cmd.rs` (`configure_init_args_remsh_flag_flows_to_init_args`)
  guards the passthrough.

**Client role is out of scope.** DREAM running as `erl -remsh n@host`
(i.e., DREAM being the *connecting* client) requires `user_drv:start/0`,
`prim_tty:init/1`, and `group.erl` -- none of which are implemented.
`prim_tty:init/1` calls into a TTY driver that DREAM doesn't have, so
`user_drv:start/0` crashes immediately. Use OTP's `erl` binary as the
remsh client; DREAM is the target.

### Summary table

| Phase | What                                      | Size   | Blocker      | Status  |
|-------|-------------------------------------------|--------|--------------|---------|
| A     | `dreamvm_user_io` Erlang process + boot   | Small  | none         | LANDED  |
| B     | Synchronous io_request round-trip (BIFs)  | Medium | none         | LANDED  |
| C     | io:get_line / get_chars / get_until BIFs  | Medium | Phase B      | LANDED  |
| D     | -remsh CLI flag + dist auto-start         | Small  | Phase A + B  | LANDED  |

Phases A + B + C + D together = **medium** overall. Phases A + D alone give
the target node the ability to accept remsh connections and handle output;
input (Phase C) completes the interactive loop.

## erly dependency

No new erly crates are needed. The io_server protocol is pure Erlang message
passing; the existing `erly-io-lib` (format rendering) and the distribution
router (`dreamvm-distribution`) already handle the cross-node delivery.

The `dreamvm_user_io` shim is pure-Erlang bytecode shipped with DREAM. It
requires no new Rust crate.

## Recommendation

**All four phases are landed as of 2026-06-06.** The complete remsh
target-node stack is in production:

1. Phase A: `dreamvm_user_io` registers as `user` at boot. LANDED.
2. Phase B: synchronous io_request round-trip wired for remote GLs. LANDED.
3. Phase C: `io:get_line` / `get_chars` / `get_until` BIFs. LANDED.
4. Phase D: `-remsh` passthrough in `init_args`; target-node documented. LANDED.

An `erl -remsh dream@host` session from an OTP client to a DREAM target
node is fully functional for both output (Phase B) and input (Phase C).
The client role (DREAM itself as `erl -remsh n@host`) remains out of scope:
it requires `prim_tty:init/1` and the full `user_drv`/`group` stack.
Document as a known limitation; use OTP `erl` as the remsh client.

## OTP source citations

- `lib/kernel/src/user_drv.erl` -- remsh flow: `start/0`, `init_remote_shell/3`,
  `start_user/0`.
- `lib/kernel/src/user_sup.erl` -- boot supervision: `check_flags/3`,
  `get_user/1`, `init/1`, `relay/1`.
- `lib/kernel/src/group.erl` -- io_server protocol: `handle_info/3`,
  `putc_request/3`, `io_reply/3`, xterm/dumb state handling.
- `lib/stdlib/src/io.erl` -- `execute_request/3`, `format/1,2,3`,
  `default_output/0`.
- `lib/stdlib/src/shell.erl` -- `start_interactive/0` calls
  `user_drv:start_shell/0`.

All citations verified against OTP source at `~/github/erlang/otp/`.
