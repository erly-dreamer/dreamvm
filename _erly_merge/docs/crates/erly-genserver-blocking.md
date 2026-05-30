# erly-genserver-blocking

**Status:** anticipated (Wave 5 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host is generic
> over the `NodeSubstrate` trait (`erly-node-substrate`), never bound to a
> concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / `reply_gen_call` and the driver-fed `SubstrateEvent`
> stream) are exactly the coarse, non-blocking `NodeSubstrate` surface; it
> binds to the trait, not the concrete type. Pre-1.0 there is no
> backcompat cost to doing this right now. See ADR 0034.
>
> **Retrofit (done -- this crate is the pilot).** This host originally
> landed bound to a concrete Node. It is the **pilot** for re-targeting
> the already-built host fleet onto `NodeSubstrate` (ADR 0034
> Wave-5-prerequisite seam work). The substrate-neutral surface
> (`spawn_genserver` + `dispatch_event` + `apply_outcome`, all generic
> over `NodeSubstrate`) is split from the concrete blocking driver
> (`run_drive_loop`, which owns the wait against `erly-node-blocking`'s
> `Node`). Sibling hosts (`erly-supervisor-host-blocking`, the `-host-*`
> family) follow the same split.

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
- **Substrate-neutral surface (generic over `NodeSubstrate`).** A foreign
  driver (DREAM) reuses these three unchanged; only the wait differs:
  - `spawn_genserver::<G, S: NodeSubstrate>(&mut substrate, name, init_args,
    thread_fn) -> Result<Pid, GenServerError<S::Error>>` -- the OTP-faithful
    `gen_server:init_it/6` sequence (gen_server.erl:2249-2272) over any
    substrate: allocate a fresh local pid registered under `name` atomically
    via `NodeSubstrate::spawn_local_named`; call `G::init(init_args)`; on init
    failure tear the process down via `NodeSubstrate::terminate_local` (which
    unregisters the name AND frees the mailbox slot, so no slot leaks per
    failed init) and return `GenServerError::InitFailed`; otherwise hand
    `(mailbox, state, pid)` to `thread_fn` and return the `Pid`. The teardown
    is a coarse per-lifecycle substrate op (`terminate_local`) the trait
    provides -- the seam ADDs the op a real host forces, it does not drop the
    OTP-faithful behavior onto callers.
  - `dispatch_event::<G>(SubstrateEvent, G::State) -> Outcome<G::State>` --
    maps one driver-fed event through the callbacks into an `Outcome`. No
    I/O, touches no substrate.
  - `apply_outcome::<G, S: NodeSubstrate>(&mut substrate, Outcome)
    -> ApplyResult<G::State>` -- performs the reply I/O the outcome carries
    (`NodeSubstrate::reply_gen_call`) and reports loop continuation.
- `run_drive_loop::<G>(&mut node, &mut mailbox, state)` -- the **concrete
  blocking convenience driver** (concrete `&mut Node`, the one place this
  crate names a concrete type). It owns the wait: blocks on `Mailbox::recv`
  with a fixed 10ms timeout, converts each `MailboxEvent` into a
  `SubstrateEvent`, and threads it through `dispatch_event` + `apply_outcome`.
  Returns when a `Stop` reply fires or the mailbox is killed; on kill,
  `terminate` receives the killed mailbox's real exit reason (`shutdown`,
  `killed`, or a crash term) verbatim, matching OTP's gen_server passing the
  parent EXIT's reason through (gen_server.erl:2377-2379). A foreign substrate
  writes its own loop over `dispatch_event` + `apply_outcome` instead.
- `SubstrateEvent` routing (in `dispatch_event`):
  - `GenCall { envelope }` routes to `handle_call`; reply via
    `apply_outcome` -> `reply_gen_call` (fire-and-forget; a disconnected peer
    is not fatal). The original envelope is cloned before hand-off so the
    reply path retains the reply tag for the `Reply` / `StopWithReply` paths.
    `Defer` leaves the envelope with the callback for later reply via
    `reply_gen_call` from any holder of the substrate / its `ReplyHandle`.
  - `Message(term)` is checked for the `{'$gen_cast', Msg}` envelope; on match
    routes to `handle_cast`, otherwise falls through to `handle_info`.
  - `SysCall { from_pid, tag, message }` routes to `handle_sys`. The `Reply`
    term is sent verbatim -- no `{ok, _}` wrapper. OTP's
    `sys:handle_system_msg` forwards `do_cmd`'s per-command reply via
    `gen:reply(From, Reply)` with no extra wrapping (sys.erl:830-840), so each
    command carries its own reply shape: `ok` (suspend / resume /
    `{terminate,_}`), `{ok, State}` (get_state / replace_state), the status
    term (get_status, no `{ok, _}`). The handler produces the full term per
    command.
  - `Exit { from, reason }` surfaces as `{'EXIT', From, Reason}` to
    `handle_info`.
  - `MonitorDown { ref_, target, reason }` surfaces as the full OTP-faithful
    5-tuple `{'DOWN', MonitorRef, process, Object, Reason}` to `handle_info`
    (erlang.erl:4546-4560). `Object` is the node-layer `target` term (`Pid`
    for pid monitors, `{Name, Node}` for named monitors); the type tag is
    always `process` (port / time_offset monitors are not yet wired through at
    v0.1).
  - `NodeUp(node)` surfaces as `{nodeup, NodeAtom}`.
  - `NodeDown { node, .. }` surfaces as `{nodedown, NodeAtom}` (the
    substrate-neutral `reason` term is dropped, matching `net_kernel`'s
    `monitor_nodes` default).
- Default `handle_sys` returns `SysReply::Ignore` (the peer's `sys:` call
  times out); consumers override to answer `sys:get_state`, `sys:get_status`,
  etc.
- Default `terminate` is a no-op.
- `GenServerError<E>`: `Substrate(E)` (the substrate's typed error from the
  spawn path -- `NodeError` when `S = Node` -- preserved as `#[source]`, not
  stringified) and `InitFailed { reason: Term }` (the term `G::init` returned).
  Generic over the substrate error so the same enum serves the blocking caller
  (`GenServerError<NodeError>`) and any foreign substrate.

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

### The blocking driver is single-threaded with `&mut Node`

Only `run_drive_loop` names a concrete `Node`. `Node` is `!Send` (it holds
`Rc<RefCell<NodeCore>>` internals), so the blocking driver's reply path
needs `&mut Node` on the same thread as the `Node` owner. The
substrate-neutral surface (`dispatch_event` + `apply_outcome`) carries no
such constraint -- a foreign substrate sets its own threading model. Two
integration patterns for the concrete-`Node` driver:

- **Single-threaded (recommended)**: run `Node::poll` and the gen_server in
  the same loop, draining the mailbox after each poll. Pass `&mut node` to
  `run_drive_loop` directly.
- **Multi-threaded (deferred replies)**: have the worker thread enqueue
  `(envelope, reply_term)` pairs over a channel; the main thread drains the
  channel after `Node::poll` and calls `Node::reply_gen_call`. The
  `GenCallEnvelope` is `Send`, so the worker hands it back to the owning thread
  rather than replying through a node handle. The `Defer` reply variant exists
  for this pattern.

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

`Mailbox::recv` returning `Err(MailboxError::Killed { reason })` means the
host has killed the mailbox (process exit or node teardown). The drive loop
forwards that real exit reason verbatim to `terminate` (`shutdown`,
`killed`, or a crash term), matching OTP's gen_server passing the parent
EXIT's reason through (gen_server.erl:2377-2379) -- it does not synthesise
`normal`.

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
| `erly-node-substrate` | 6 | The `NodeSubstrate` seam: `SubstrateEvent`, `GenCallEnvelope`, `SystemMessage`, `SpawnOptions`, `terminate_local`; the generic surface binds here |
| `erly-node-blocking` | 7 | Concrete `Node` for `run_drive_loop` only (the blocking driver); implements `NodeSubstrate` |
| `erly-symbols` | 1 | `Atom`, `Pid` |
| `erly-etf` | 2 | `Term` (reply terms, cast envelope decoding) |
| `thiserror` | -- | `GenServerError<E>` derive |

Dev: `erly-node-substrate-conformance` -- `StubSubstrate` (foreign-scheduler
substrate) for the cross-substrate test proving the callback model runs
off a concrete `Node`. `erly-otp-harness` (features = `["mock"]`) --
`MockAdapter` for live-wire drive-loop tests.

---

## Test coverage

`tests/callback_dispatch.rs` -- callback-level unit tests exercising
`handle_call` / `handle_cast` / `handle_sys` reply variants in isolation
(echo via `Reply`, cast `Continue` accumulation, `CallReply::Stop`,
`handle_sys` Reply / selective Ignore / default Ignore, envelope `Clone`
for `Defer` storage).

`tests/drive_loop.rs` -- integration tests against a real
`erly-node-blocking` `Node` over an in-process dist handshake (no mock
adapter; genuine Node + mailbox + dist connection):

- `killed_mailbox_forwards_real_reason_to_terminate` -- the killed
  mailbox's real reason (`shutdown`) reaches `terminate`, not a synthesised
  `normal` (gen_server.erl:2377-2379).
- `sys_suspend_replies_bare_ok` / `sys_get_status_replies_status_term_unwrapped`
  / `sys_get_state_replies_single_ok_wrap` -- per-command sys reply shape,
  no spurious `{ok, _}` wrap.
- `failed_init_frees_mailbox_slot` -- `spawn_genserver`'s own OTP-faithful
  init-failure teardown: on `G::init -> Err` it surfaces
  `GenServerError::InitFailed` and calls `NodeSubstrate::terminate_local`,
  freeing the mailbox slot (subscribed-pid count returns to baseline; name
  unregistered) -- not just an `unregister` that would leak the slot.

`tests/cross_substrate.rs` -- the seam payoff (the gen_server model runs on
a foreign substrate via the spike's `StubSubstrate`, no `Node`, no I/O):

- `counter_runs_on_foreign_stub_substrate` -- `spawn_genserver` runs the
  full spawn+init sequence, then a `Counter` `GenServer` is driven through
  the generic `dispatch_event` + `apply_outcome` surface; the stub records
  the `reply_gen_call` ops the callback model emitted, and `terminate_local`
  frees the process slot. Proves the model is substrate-neutral.
- `failing_init_frees_slot_on_foreign_substrate` -- `spawn_genserver`'s
  init-failure teardown is substrate-neutral too: on `G::init -> Err` it
  calls `NodeSubstrate::terminate_local`, freeing the stub's process slot.

Live differential testing against real OTP gen_server peers is provided by
composition into higher-level integration tests.
