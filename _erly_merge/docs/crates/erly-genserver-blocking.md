# erly-genserver-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin blocking-runtime bridge over `erly-genserver-core`. See
`docs/crates/erly-genserver-core.md` for the full behaviour, scope, and design
notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-genserver-core` (8) and `erly-node-blocking` (7) for the concrete drive
loop; also depends on `erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-genserver-core` (the substrate-generic gen_server
model; re-exported in full), `erly-node-blocking` (concrete `Node` + `Mailbox`
for `run_drive_loop` and `handle_node_event`), `erly-node-substrate`
(`SubstrateEvent` for the `From<MailboxEvent>` conversion in `run_drive_loop`).

`erly-genserver-blocking` is a thin convenience layer. It adds two concrete
pieces on top of the substrate-generic model and re-exports the full
`erly-genserver-core` surface so callers need only one dependency:

- **`run_drive_loop`**: the blocking convenience driver that owns the wait
  (`Mailbox::recv`) against `erly-node-blocking`'s `Node`. Each iteration calls
  `Node::poll(10ms)` first to drive I/O and dispatch peer connect/disconnect
  events through the gen_server callbacks, then `Mailbox::recv(10ms)` for the
  next inbound message. Without the `poll` step, no I/O is driven and
  `SubstrateEvent::NodeUp` / `NodeDown` dispatch arms are unreachable.
- **`handle_node_event`**: the per-event BYO-loop helper for callers that
  drive the poll loop themselves.

The substrate-generic gen_server model (the `GenServer` trait, reply enums,
`dispatch_event`, `apply_outcome`, `spawn_genserver`, `classify` and the
`outcome_from_*` mappers, `Outcome`, `ApplyResult`, `GenServerError`) lives in
`erly-genserver-core`. A bring-your-own-runtime caller  links
`erly-genserver-core` directly; `erly-genserver-tokio` is the async sibling.

---

## Scope

### In scope

- `GenServer` trait with `fn init`, `fn handle_call`, `fn handle_cast`,
  `fn handle_info`, `fn handle_sys`, `fn terminate`: synchronous callbacks
  with associated `State` type (`Send + 'static`).
- Reply types: `CallReply<S>` (`Reply`, `Defer`, `Stop`),
  `CastReply<S>` (`Continue`, `Stop`), `InfoReply<S>` (`Continue`, `Stop`),
  `SysReply<S>` (`Reply`, `Ignore`).
- **Substrate-neutral surface (generic over `NodeSubstrate`).** A foreign
  driver  reuses these three unchanged; only the wait differs:
  - `spawn_genserver::<G, S: NodeSubstrate>(&mut substrate, name, init_args,
    thread_fn) -> Result<Pid, GenServerError<S::Error>>`: the OTP-faithful
    `gen_server:init_it/6` sequence (gen_server.erl:2249-2272) over any
    substrate: allocate a fresh local pid registered under `name` atomically
    via `NodeSubstrate::spawn_local_named`; call `G::init(init_args)`; on init
    failure tear the process down via `NodeSubstrate::terminate_local` (which
    unregisters the name AND frees the mailbox slot, so no slot leaks per
    failed init) and return `GenServerError::InitFailed`; otherwise hand
    `(mailbox, state, pid)` to `thread_fn` and return the `Pid`. The teardown
    is a coarse per-lifecycle substrate op (`terminate_local`) the trait
    provides; the seam ADDs the op a real host forces, it does not drop the
    OTP-faithful behavior onto callers.
  - `dispatch_event::<G>(SubstrateEvent, G::State) -> Outcome<G::State>`:
    maps one driver-fed event through the callbacks into an `Outcome`. No
    I/O, touches no substrate.
  - `apply_outcome::<G, S: NodeSubstrate>(&mut substrate, Outcome)
    -> ApplyResult<G::State>`: performs the reply I/O the outcome carries
    (`NodeSubstrate::reply_gen_call`) and reports loop continuation.
- `run_drive_loop::<G>(&mut node, pid, &mut mailbox, state, init_timeout)`:
  the **concrete blocking convenience driver** (concrete `&mut Node`, the one
  place this crate names a concrete type). Each iteration calls
  `Node::poll(10ms)` first to drive I/O and dispatch peer connect/disconnect
  events (`NodeEvent::PeerConnected` / `PeerDisconnected`) through the
  gen_server callbacks, then `Mailbox::recv(10ms)` for the next inbound
  message. Without the `poll` step, no I/O is driven and
  `SubstrateEvent::NodeUp` / `NodeDown` dispatch arms are unreachable. The
  `pid` + `init_timeout` params carry the receive-timeout leg: each mailbox
  event is threaded through `TimeoutTimer::intercept` before dispatch and the
  applied outcome's `ContinueTimeout` arms the next timer. **`Node` hosts no
  timer engine**, so any timeout return (init or callback) panics loud at the
  arm rather than being silently dropped; the leg is usable only on a
  timer-hosting substrate (the caller's wheel), which drives its own loop over the
  same core primitives. Returns when a `Stop` reply fires or the mailbox is
  killed; on kill, `terminate` receives the killed mailbox's real exit reason
  (`shutdown`,
  `killed`, or a crash term) verbatim, matching OTP's gen_server passing the
  parent EXIT's reason through (gen_server.erl:2377-2379).
- **Init-continue chain (`run_drive_loop`).** Before the first mailbox
  receive, `run_drive_loop` dispatches `GenServer::init_continue` (OTP's
  `{ok, State, {continue, Continue}}`) through `GenServer::handle_continue`
  via `dispatch_continue`, chaining on `ContinueApply::Chain` until the
  state settles. This is the init-returns-fast contract: heavy warm-up runs
  after the pid is live and callable but before any inbound message is
  handled (gen_server.erl:2290-2298 runs the `{continue, _}` step ahead of
  the receive; `handle_action` decodes the continue action at
  gen_server.erl:2597). A continue leg returning a receive-timeout /
  hibernate owns the post-init disposition (so `init_timeout` is not
  additionally armed); a continue leg that stops runs `terminate` and
  returns. Callback-triggered continue (from `handle_call` /
  `handle_cast` / `handle_info`) remains unreachable pending the core
  "callback reply types cannot request a continue" gap; see
  `docs/crates/erly-genserver-core.md`.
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
    term is sent verbatim, no `{ok, _}` wrapper. OTP's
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
  times out); callers override to answer `sys:get_state`, `sys:get_status`,
  etc.
- Default `terminate` is a no-op.
- `GenServerError<E>`: `Substrate(E)` (the substrate's typed error from the
  spawn path, `NodeError` when `S = Node`, preserved as `#[source]`, not
  stringified) and `InitFailed { reason: Term }` (the term `G::init` returned).
  Generic over the substrate error so the same enum serves the blocking caller
  (`GenServerError<NodeError>`) and any foreign substrate.

### Free-function driver helper

- `handle_node_event::<G>(&mut node, state, event: NodeEvent) -> ApplyResult<G::State>`:
  the **per-event BYO-loop helper**: maps `NodeEvent::PeerConnected` to
  `SubstrateEvent::NodeUp` and `NodeEvent::PeerDisconnected` to
  `SubstrateEvent::NodeDown` (with the typed `NodeDownCause` lowered to its OTP
  `nodedown_reason` atom term via the same mapping as `pg-host-blocking`).
  All other `NodeEvent` variants are silently ignored (`ApplyResult::Continue`
  with state unchanged). Use from a BYO poll loop alongside the mailbox drain;
  a foreign substrate writes its own loop over `dispatch_event` +
  `apply_outcome` instead.

### Re-exports of the concrete substrate vocabulary

Alongside the full `erly-genserver-core` surface, the driver's own
arguments are nameable from the crate root, so a consumer needs no direct
dependency on the defining crate: `Node`, `Mailbox`, `NodeEvent` (from
`erly-node-blocking`) and `Pid` (from `erly-symbols`) -- what
`run_drive_loop` and `handle_node_event` take.

### Out of scope

#### Out of domain

- **`code_change/3`**: hot code reload coordination belongs to `erly-appup` and
  related machinery, not the per-process callback surface. A Rust-side
  gen_server does not reload its own Rust code while running.
- **Thread ownership**: `spawn_genserver` does not own or spawn threads. The
  caller-supplied `thread_fn` decides where the drive loop runs (current
  thread, a dedicated worker, a thread pool). This preserves the project's
  "the runtime is the caller's" discipline (`erly-node-blocking` owns no
  executor; gen_server inherits).
- **Trap-exit policy ownership**: `spawn_genserver` is core-owned and uses
  `G::trap_exit()` when creating the local mailbox. The blocking bridge does
  not add a second runtime-specific override; callers choose by overriding
  the callback default or by spawning a custom mailbox directly.

### Known gaps (in-domain, not yet implemented)

None. The init-continue path is now wired through `run_drive_loop`
(see the Init-continue chain scope bullet) and the continue surface
(`ContinueReply`, `ContinueApply`, `continue_apply_from_reply`,
`dispatch_continue`) is re-exported. The only continue path still
unreachable is callback-triggered continue (from `handle_call` /
`handle_cast` / `handle_info`), which is blocked on the core
"callback reply types cannot request a continue" gap and tracked
there, not here (this crate cannot resolve it without a core reply-enum
change).

### Deferred (with engineering reason)

- **Non-`process` monitor type tags.** The 5-tuple `'DOWN'` always stamps
  `process` as the type. OTP also emits `port` and `time_offset` monitor
  downs; wiring those requires `MailboxEvent::MonitorDown` to carry the
  monitor type from `erly-node-blocking`. Blocked on that upstream change.
- **Panic-to-exit translation.** Callbacks that panic currently unwind the
  worker thread; the pid's mailbox becomes dead-letter and peer-side links
  fire a DOWN/EXIT with reason `killed`. OTP gen_server traps the callback
  exception and exits with `{Reason, Stack}`. Adding `catch_unwind` around
  each callback dispatch is mechanical; the open question is the
  Rust-panic-to-Erlang-exit-term mapping (Rust's `Box<dyn Any + Send>`
  panic payload has no canonical Erlang term representation, so the
  OTP-faithful `{Reason, Stack}` shape requires a convention for
  `Reason`).
- **Automatic name unregistration on stop.** When the drive loop exits via
  a `Stop` reply, the pid's mailbox closes but the registered name stays
  bound to the now-dead pid. Callers that need auto-unregister can call
  `node.unregister_name(name)` from `terminate`. Threading the name into
  the drive loop is straightforward; the narrow open question is what to
  do when `terminate` itself panics before unregister runs (OTP's runtime
  cleans up regardless; a Rust `catch_unwind` wrapper would match that).

### Speculative ergonomics (ship when a caller anchors the shape)

- **`format_status/1` callback.** OTP gen_servers customise
  `sys:get_status` output via `format_status/1`. The current `handle_sys`
  surface delegates the entire reply term to the caller, so formatting
  can be done by hand inside `handle_sys`. A dedicated callback earns its
  place when a caller wants OTP's standard split between status
  formatting and sys dispatch.

---

## Design notes

### The blocking driver is single-threaded with `&mut Node`

Only `run_drive_loop` names a concrete `Node`. `Node` is `!Send` (it holds
`Rc<RefCell<NodeCore>>` internals), so the blocking driver's reply path
needs `&mut Node` on the same thread as the `Node` owner. The
substrate-neutral surface (`dispatch_event` + `apply_outcome`) carries no
such constraint; a foreign substrate sets its own threading model. Two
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
`{Tag, Reply}` framing, not a wrapper the responder adds. Re-adding a
`{ok, _}` wrap here would double-wrap get_state (`{ok, {ok, State}}`) and
mis-wrap get_status (`{ok, status_tuple}`).

### Mailbox kill = clean exit

`Mailbox::recv` returning `Err(MailboxError::Killed { reason })` means the
host has killed the mailbox (process exit or node teardown). The drive loop
forwards that real exit reason verbatim to `terminate` (`shutdown`,
`killed`, or a crash term), matching OTP's gen_server passing the parent
EXIT's reason through (gen_server.erl:2377-2379); it does not synthesise
`normal`.

---

## Runtime stance

Blocking bridge. Pairs with `erly-node-blocking` (and any other
`NodeSubstrate` impl). No async.

---

## Definition of done

v0.1 ships:

- `run_drive_loop` concrete blocking driver over `erly-node-blocking` `Node`
  and `Mailbox`.
- `handle_node_event` free-function BYO-loop helper.
- Re-exports of the full `erly-genserver-core` public surface: `GenServer`,
  `Dispatch`, `ApplyResult`, `Outcome`, `CallReply`, `CastReply`, `InfoReply`,
  `SysReply`, `ContinueReply`, `ContinueApply`, `GenServerError`,
  `apply_outcome`, `classify`, `dispatch_event`, `dispatch_continue`,
  `continue_apply_from_reply`, `outcome_from_call_reply`,
  `outcome_from_cast_reply`, `outcome_from_info_reply`, `outcome_from_sys_reply`,
  `spawn_genserver`, plus `Term` and `GenCallEnvelope` -- the callback
  vocabulary of the re-exported `GenServer` trait, which the re-export
  gate does not see because it skips trait method signatures.
- Re-exports of the driver's own arguments: `Node`, `Mailbox`, `NodeEvent`
  (from `erly-node-blocking`); `Pid` (from `erly-symbols`).
- Integration tests in `tests/drive_loop.rs` against a real
  `erly-node-blocking` `Node` covering the killed-mailbox path, sys reply
  shapes, init-failure teardown, and `handle_node_event` routing; and
  `tests/init_continue.rs` covering the init-continue chain running (in
  order, to completion) before any mailbox message, plus the no-continue
  default.

---

## Performance budget

Inherits `erly-genserver-core`'s budget: cold-path, mailbox-bound
(10ms recv timeout), callback dispatch overhead dominated by user code.
Deferred benchmarks per ADR 0015.

---

## Test strategy

**ADR-0036 N/A posture** (inherits from `erly-genserver-core`): the callback-
dispatch state machine has no remote OTP `gen_server` component to differential
against at this tier in isolation. See `erly-genserver-core.md` `## ADR-0008
oracle posture` for the full rationale. Live differential testing against real
OTP gen_server peers is provided by composition into higher-level integration
tests.

`tests/drive_loop.rs`: 9 integration tests against a real
`erly-node-blocking` `Node` over an in-process dist handshake (no mock adapter;
genuine Node + mailbox + dist connection):

- `killed_mailbox_forwards_real_reason_to_terminate`: the killed mailbox's
  real reason (`shutdown`) reaches `terminate`, not a synthesised `normal`
  (gen_server.erl:2377-2379).
- `sys_suspend_replies_bare_ok` / `sys_get_status_replies_status_term_unwrapped`
  / `sys_get_state_replies_single_ok_wrap`: per-command sys reply shape, no
  spurious `{ok, _}` wrap.
- `failed_init_frees_mailbox_slot`: `spawn_genserver`'s OTP-faithful
  init-failure teardown: on `G::init -> Err` it surfaces
  `GenServerError::InitFailed` and calls `NodeSubstrate::terminate_local`,
  freeing the mailbox slot (subscribed-pid count returns to baseline; name
  unregistered).
- `gen_cast_mailbox_event_reaches_handle_cast`: a real mailbox event carrying
  `{'$gen_cast', Msg}` reaches `handle_cast` through the concrete
  `SubstrateEvent::from(MailboxEvent)` bridge used by `run_drive_loop`.
- `handle_node_event_peer_connected_dispatches_nodeup_to_handle_info` --
  `NodeEvent::PeerConnected` is routed through `handle_node_event` to
  `SubstrateEvent::NodeUp` and surfaces as `{nodeup, NodeAtom}` in
  `handle_info`.
- `handle_node_event_peer_disconnected_dispatches_nodedown_to_handle_info` --
  `NodeEvent::PeerDisconnected` routes to `SubstrateEvent::NodeDown` and
  surfaces as `{nodedown, NodeAtom}` in `handle_info`.
- `handle_node_event_other_variants_are_silently_ignored`: all other
  `NodeEvent` variants produce `ApplyResult::Continue` with state unchanged.

`tests/init_continue.rs`: the init-continue chain wired through
`run_drive_loop` against a real `Node`:

- `init_continue_chain_runs_before_mailbox_messages`: `init_continue`
  returns a `warmup` continue that chains `finalize`; both `handle_continue`
  legs run, in order, to completion before either pre-queued mailbox message
  reaches `handle_info`.
- `no_init_continue_dispatches_no_handle_continue`: a `None` `init_continue`
  (the default) dispatches no `handle_continue`; the first event handled is
  the mailbox message.

Callback-level unit tests and the cross-substrate seam payoff tests live in
`erly-genserver-core/tests/`.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-genserver-core` | 8 | The substrate-generic gen_server model; re-exported in full (same-layer DAG, ADR 0009) |
| `erly-node-blocking` | 7 | Concrete `Node` + `Mailbox` for `run_drive_loop` and `handle_node_event` |
| `erly-node-substrate` | 6 | `SubstrateEvent` for the `From<MailboxEvent>` conversion in `run_drive_loop` |

Dev: `erly-erldist`, `erly-erldist-blocking`, and `erly-epmd-blocking` provide
the in-process distribution handshake used by the live-wire drive-loop tests;
`erly-etf` and `erly-symbols` provide test term and identity fixtures.

---

## Open questions

None.
