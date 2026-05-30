# erly-genserver-blocking

**Status:** anticipated (Wave 5 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit (already-built crate).** This host already landed bound to a
> concrete Node. It is one of the already-built hosts ADR 0034 names for
> re-targeting onto `NodeSubstrate` as part of the Wave-5-prerequisite
> seam work; the re-target is mechanical (lift the `&Node` calls onto
> `&mut impl NodeSubstrate`) and must land before the `ready` flip.

**Purpose:** Blocking gen_server callback model for Rust-side BEAM processes
hosted by `erly-node-blocking`. A consumer-supplied [`GenServer`]
implementation drives a mailbox loop on a worker thread, dispatching inbound
gen_call / gen_cast / arbitrary messages / sys-protocol calls / link-and-
monitor signals to the appropriate callback. The blocking sibling of
`erly-genserver-tokio`.

---

## Scope

### In scope

- `GenServer` trait with `fn init`, `fn handle_call`, `fn handle_cast`,
  `fn handle_info`, `fn handle_sys`, `fn terminate` -- synchronous callbacks
  with associated `State` type (`Send + 'static`).
- Reply types: `CallReply<S>` (`Reply`, `Defer`, `Stop`),
  `CastReply<S>` (`Continue`, `Stop`), `InfoReply<S>` (`Continue`, `Stop`),
  `SysReply<S>` (`Reply`, `Ignore`).
- `spawn_genserver::<G>(node, name, init_args, thread_fn)` -- allocates a
  fresh local pid, registers it under `name` atomically via
  `Node::spawn_local_named`, calls `G::init`, and hands
  `(mailbox, state, pid)` to the consumer-supplied `thread_fn`. Returns the
  allocated `Pid` on success; on `init` failure, unregisters the name and
  returns `GenServerError::InitFailed { reason }`.
- `run_drive_loop::<G>(&mut node, &mut mailbox, state)` -- the canonical
  mailbox drive loop. Blocks on `Mailbox::recv` with a fixed 10ms timeout and
  dispatches each event. Returns when a `Stop` reply fires or the mailbox is
  killed; on kill, `terminate` receives the killed mailbox's real exit reason
  (`shutdown`, `killed`, or a crash term) verbatim, matching OTP's gen_server
  passing the parent EXIT's reason through (gen_server.erl:2377-2379).
- Drive loop event routing:
  - `MailboxEvent::GenCall { envelope }` routes to `handle_call`; reply via
    `Node::reply_gen_call` (fire-and-forget; a disconnected peer is not
    fatal). The original envelope is cloned before hand-off so the drive loop
    retains the reply tag for the `Reply` / `StopWithReply` paths. `Defer`
    leaves the envelope with the callback for later reply via
    `Node::reply_gen_call` from any thread holding `&mut Node`.
  - `MailboxEvent::Message(term)` is checked for the `{'$gen_cast', Msg}`
    envelope; on match routes to `handle_cast`, otherwise falls through to
    `handle_info`.
  - `MailboxEvent::SysCall { from_pid, tag, message }` routes to
    `handle_sys`. The `Reply` term is sent verbatim -- the drive loop adds no
    `{ok, _}` wrapper. OTP's `sys:handle_system_msg` forwards `do_cmd`'s per-
    command reply via `gen:reply(From, Reply)` with no extra wrapping
    (sys.erl:830-840), so each command carries its own reply shape: `ok`
    (suspend / resume / `{terminate,_}`), `{ok, State}` (get_state /
    replace_state), the status term (get_status, no `{ok, _}`). The handler
    produces the full term per command.
  - `MailboxEvent::Exit { from, reason }` surfaces as `{'EXIT', From, Reason}`
    to `handle_info`.
  - `MailboxEvent::MonitorDown { ref_, target, reason }` surfaces as the full
    OTP-faithful 5-tuple `{'DOWN', MonitorRef, process, Object, Reason}` to
    `handle_info` (erlang.erl:4546-4560). `Object` is the node-layer `target`
    term (`Pid` for pid monitors, `{Name, Node}` for named monitors); the type
    tag is always `process` (port / time_offset monitors are not yet wired
    through at v0.1).
  - `MailboxEvent::NodeUp(node)` surfaces as `{nodeup, NodeAtom}`.
  - `MailboxEvent::NodeDown { node, .. }` surfaces as `{nodedown, NodeAtom}`.
- Default `handle_sys` returns `SysReply::Ignore` (the peer's `sys:` call
  times out); consumers override to answer `sys:get_state`, `sys:get_status`,
  etc.
- Default `terminate` is a no-op.
- `GenServerError`: `Node(NodeError)`, `InitFailed { reason: Term }`.

### Out of scope

- **Non-`process` monitor type tags** (deferred-with-engineering-reason): the
  5-tuple `'DOWN'` always stamps `process` as the type. OTP also emits `port`
  and `time_offset` monitor downs; wiring those requires `MailboxEvent::
  MonitorDown` to carry the monitor type from `erly-node-blocking`. Trigger: a
  consumer monitoring ports or the time offset.
- **Panic-to-exit translation** (deferred-with-engineering-reason): callbacks
  that panic currently unwind the worker thread; the pid's mailbox becomes
  dead-letter and peer-side links fire a DOWN/EXIT with reason `killed`. OTP
  gen_server traps the callback exception and exits with `{Reason, Stack}`.
  Adding `catch_unwind` around each callback dispatch is mechanical but
  requires deciding the exit-reason shape (`{erlang_error, Reason}` vs
  `killed` vs other); deferred until a consumer needs structured callback
  panics for supervisor restart classification.
- **`trap_exit` opt-in from `spawn_genserver`** (deferred-with-engineering-
  reason): `spawn_genserver` hard-codes `trap_exit = false`. Consumers that
  want to trap exits must subscribe a custom mailbox via
  `node.spawn_local_named` directly and wire the drive loop manually.
  Trigger: a consumer building a supervisor-style genserver that needs to
  observe linked-child exits.
- **`continue` callback** (deferred-with-engineering-reason): OTP added
  `{noreply, State, {continue, Term}}` and a `handle_continue/2` callback for
  fire-and-forget post-init work in OTP 21. Trigger: a consumer porting an
  Elixir / Erlang gen_server that uses `handle_continue`.
- **`code_change/3`** (out-of-domain): hot code reload coordination belongs
  to `erly-appup` and related machinery, not the per-process callback
  surface. A Rust-side gen_server does not reload its own Rust code while
  running.
- **`format_status/1`** (deferred-with-engineering-reason): OTP gen_servers
  customise `sys:get_status` output via `format_status/1`. The current
  `handle_sys` surface delegates the entire reply term to the consumer, so
  formatting can be done by hand inside `handle_sys`. A dedicated callback
  earns its place once a consumer wants the OTP-standard split. Trigger: a
  consumer that wants `sys:get_status` output to match OTP's exact shape
  without writing the dispatch by hand.
- **Thread ownership** (out-of-domain): `spawn_genserver` does not own or
  spawn threads. The consumer-supplied `thread_fn` decides where the drive
  loop runs (current thread, a dedicated worker, a thread pool). This
  preserves the project's "the runtime is the consumer's" discipline
  (`erly-node-blocking` owns no executor; gen_server inherits).
- **Automatic name unregistration on stop** (deferred-with-engineering-
  reason): when the drive loop exits via a `Stop` reply, the pid's mailbox
  closes but the registered name stays bound to the now-dead pid. Consumers
  that need auto-unregister should call `node.unregister_name(name)` from
  `terminate`. Threading the name into the drive loop is straightforward but
  requires a stable choice for what to do when `terminate` panics; deferred
  until a consumer asks.

---

## Design notes

### Drive loop is single-threaded with `&mut Node`

`Node` is `!Send` (it holds `Rc<RefCell<NodeCore>>` internals). The drive
loop's reply path therefore needs `&mut Node` on the same thread as the
`Node` owner. Two integration patterns are documented on `spawn_genserver`:

- **Single-threaded (recommended)**: run `Node::poll` and the gen_server in
  the same loop, draining the mailbox with `try_recv` after each poll. Pass
  `&mut node` to `run_drive_loop` directly.
- **Multi-threaded (deferred replies)**: have the worker thread enqueue
  `(envelope, reply_term)` pairs over a channel; the main thread drains the
  channel after `Node::poll` and calls `Node::reply_gen_call`. The `Defer`
  reply variant exists for this pattern.

### Sys-reply shape (no `{ok, _}` wrapping)

The drive loop sends each sys command's reply term verbatim. `sys.erl`'s
`handle_system_msg` forwards `do_cmd`'s per-command reply via
`gen:reply(From, Reply)` with NO extra wrapping (`sys.erl:830-841`). Each
command carries its own reply shape: `ok` (suspend / resume /
`{terminate, _}`), `{ok, State}` (get_state / replace_state), `{ok, NMisc}`
(change_code), and the bare status tuple (get_status). The handler produces
the full term; the drive loop does not reshape it.

The `{ok, _}` that the caller-side `send_system_msg` unwraps (`sys.erl:750`)
is `gen:call`'s own transport envelope, applied by `reply_gen_call`'s
`{Tag, Reply}` framing -- not a wrapper the responder adds. Re-adding a
`{ok, _}` wrap here would double-wrap get_state (`{ok, {ok, State}}`) and
mis-wrap get_status (`{ok, status_tuple}`).

### Mailbox kill = clean exit

`Mailbox::recv` returning `Err(killed)` means the host has killed the
mailbox (process exit or node teardown). The drive loop synthesises
`normal_atom()` as the terminate reason; consumers can detect a non-clean
kill by tracking state inside `terminate`.

---

## Performance budget

- Cold path: no measurements required; the drive loop is mailbox-bound
  (10ms recv timeout). Callback dispatch overhead is dominated by user
  code.
- Deferred benchmarks per ADR 0015.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-blocking` | 7 | Node substrate: pid allocation, mailbox, gen_call, sys, exit |
| `erly-symbols` | 1 | `Atom`, `Pid` |
| `erly-etf` | 2 | `Term` (reply terms, cast envelope decoding) |
| `thiserror` | -- | error derive |

Dev: `erly-otp-harness` (features = `["mock"]`) -- `MockAdapter` for
callback-dispatch unit tests without a live peer.

---

## Test coverage

`tests/callback_dispatch.rs` -- 11 unit tests:

- `echo_server_init_ok` -- `G::init` returns state.
- `echo_server_call_echoes_request` -- `handle_call` echo via `Reply`.
- `echo_server_cast_increments_counter` -- `handle_cast` Continue.
- `echo_server_multiple_casts_accumulate` -- state threads across casts.
- `stop_server_call_stop_returns_stop_variant` -- `CallReply::Stop`.
- `stop_server_call_nonstop_returns_reply` -- `Reply` path on non-stop.
- `init_failure_propagates_reason` -- `Err(reason)` from `init`.
- `sys_aware_server_get_state_replies` -- `handle_sys` Reply path.
- `sys_aware_server_get_status_ignored` -- selective ignore by message kind.
- `default_handle_sys_ignores_all` -- default trait impl ignore.
- `gen_call_envelope_clones` -- envelope is `Clone` for `Defer` storage.

Tests use `MockAdapter` from `erly-otp-harness` to drive the node without
a live peer. Live differential testing against real OTP gen_server peers
is provided by composition into higher-level integration tests.
