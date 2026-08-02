# erly-node-substrate

**Status:** ready (v0.1)
**Release:** v0.1

Sans-io trait crate. `erly-node-blocking` and `erly-node-tokio` both
implement it (the tokio node via `NodeSubstrateGuard<'a>`). Host crates
(layer 8) compose against the trait so they can target either runtime
without a recompile of caller code. Cross-substrate behaviour is
pinned by `erly-node-substrate-conformance::run_all`.

**Layer:** 6 (sans-io trait crate; below `erly-node-{blocking,tokio}`
at layer 7 so both Node siblings *and* the layer-8 host crates can
depend on it without an upward edge -- finalized against the real dep
graph in `crates/xtask/src/main.rs::layer_map` at build time).

**Dependencies:** `erly-symbols` (identity types: `Pid`, `Ref`,
`Atom`, `NodeName`, `MonitorTarget`), `erly-etf` (`Term` for message /
reason payloads), and `erly-erldist` -- the wire-level `NodeDownReason`
maps into [`NodeDownCause`](src/events.rs) via `From` so the node-tier
boundary lowers the wire reason to the caller-facing event without
forcing each Node crate to duplicate the mapping. (`erly-erldist`
itself is sans-io; no runtime crosses this seam.) No `erly-node-*`, no
runtime (`tokio` / threads / `nix`). Sans-io per ADR 0002.

**Peer-OTP:** n/a (no wire surface; this crate is a pure abstraction
boundary).

## What this crate is

The seam ADR 0034 introduces: a single **sans-io** trait,
`NodeSubstrate`, that the OTP-service host crates target instead of a
concrete `&mut Node`. It is *sans-io applied to the process substrate*
-- the trait exposes only the **non-blocking** operations the host
logic performs (spawn, send, monitor, link, exit, register, timers,
reply); **all *waiting* is driver-supplied** (the caller polls its own
substrate and feeds events into the host). The trait carries no `recv`,
no `poll(timeout)`, no `await`.

Three runtime shapes implement it from one synchronous definition:

- `erly-node-blocking` -- the driver blocks on `node.poll(timeout)`;
  trait ops are direct `NodeCore` (`Rc<RefCell<…>>`) mutations.
- `erly-node-tokio` -- the trait is implemented on
  `NodeSubstrateGuard<'a>` (wraps `tokio::sync::MutexGuard<'a, NodeCore>`),
  returned by `Node::substrate().await`. The caller awaits the lock in
  its drive loop; trait ops are then sync mutations on the guard.
  The `await` lives in `Node::substrate()`, never behind a trait method,
  so the sync trait suffices unchanged.
- A **bring-your-own cooperative scheduler**  -- the VM's
  scheduler runs the host logic on the owning thread and yields at
  reduction boundaries; trait ops map onto the VM's process table, and
  the impl charges reductions / yields *inside itself*, invisible to
  the host.

The host crate is the caller; this crate is the contract. A
BYO-runtime gets erly's supervisor / gen_server / pg / global / code /
io / net_kernel / erpc host-service logic for free by implementing this
one trait (the host-tier analogue of ADR 0029's "what the BYO-scheduler
caller gets for free" at the codec tier).

## Scope

### Re-exports

```text
pub use erly_erldist::{SpawnOptList, SpawnOption};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};
```

The trait and its value types hand all of these back:
`SpawnOpts::from_erldist_options` takes a `SpawnOptList` of
`SpawnOption`s,
`SubstrateEvent::to_term` a `Term`, `monitor` a `MonitorTarget`,
`reply_spawn_request` a `Ref`, and the events name peers and processes
by `NodeName` / `Pid` / `Atom`. An implementor or a host driving the
trait should not need direct dependencies on `erly-erldist`,
`erly-etf` or `erly-symbols` to spell them.

### In scope

The trait, its associated types, and the value types the operations
take and return that are not already owned by `erly-symbols` /
`erly-etf`. The operation surface is the coarse per-message /
per-lifecycle set the host crates already call on `erly-node-blocking`
(the implementer finalizes the exact signatures against the real Node
API in `docs/crates/erly-node-blocking.md`):

- **Associated types** the host treats opaquely:
  - `Mailbox` -- the inbound-event handle a spawned local pid owns
    (bounded by a small `MailboxLike` trait or surfaced through the
    event-feed model -- decided at build time; the host names it by
    bound, never by concrete type).
  - `Error` -- the substrate's typed error
    (`std::error::Error + Send + Sync + 'static`); the host maps it
    into its own error enum via `#[from]`.

- **Identity / allocation** (non-blocking):
  - `local_pid(&mut self) -> Pid`, `local_ref(&mut self) -> Ref`
    -- fresh identity allocation.
  - *No `self_pid`.* The Node has no single owner pid; a host allocates and
    stores its own pid via `local_pid` (or via the pid `spawn_local_named`
    returns), exactly as `EchoHost` does in the spike. Dropped from the
    surface during the buildout.

- **Spawn** (non-blocking):
  - `spawn_local(&mut self, options: SpawnOptions)
    -> Result<(Pid, Self::Mailbox), Self::Error>`. (Returns a `Result` for
    a uniform trait surface even though the `Node` impl is infallible; a
    foreign substrate may have a fallible unnamed spawn.)
  - `spawn_local_named(&mut self, name: Atom, options: SpawnOptions)
    -> Result<(Pid, Self::Mailbox), Self::Error>` -- atomic
    allocate-and-register (the operation `erly-genserver-blocking`'s
    `spawn_genserver` already names).
  - `terminate_local(&mut self, pid: &Pid)` -- the teardown counterpart:
    terminate a locally-spawned process, freeing its per-process resources
    (unregister name, fire EXIT to links / DOWN to monitors, unsubscribe
    mailbox). Distinct from `exit` (which only sends a signal); infallible
    and idempotent (no-op for an unknown pid). The op
    `erly-genserver-blocking`'s `spawn_genserver` needs for the OTP-faithful
    `gen_server:init_it/6` init-failure teardown (gen_server.erl:2249-2272);
    without it a host leaks one process slot per failed init.

- **Send** (non-blocking, fire-and-forget per OTP `!`):
  - `send(&mut self, target: SendTarget, message: Term)
    -> Result<(), Self::Error>` -- subsumes `send_reg` (the
    `SendTarget::LocalName` / `RemoteName` variants).

- **Monitor / link** (non-blocking):
  - `monitor(&mut self, from: Pid, target: MonitorTarget)
    -> Result<Ref, Self::Error>`,
    `demonitor(&mut self, from: Pid, ref_: Ref)
    -> Result<(), Self::Error>`.
  - `link(&mut self, from: Pid, to: LinkTarget)`,
    `unlink(&mut self, from: Pid, to: LinkTarget)`. Local link targets
    must be substrate-issued pids. Mailbox-less issued pids may still
    be valid hosted process identities; fabricated same-node pids fail.

- **Exit** (non-blocking):
  - `exit(&mut self, to: Pid, reason: Term)
    -> Result<(), Self::Error>`.

- **Name registry** (non-blocking):
  - `register(&mut self, name: Atom, pid: Pid)`,
    `unregister(&mut self, name: Atom)`,
    `whereis(&self, name: &Atom) -> Option<Pid>`.

- **Node-state queries** (read-only, non-blocking; added by the
  `erly-global-host-blocking` retrofit):
  - `is_process_alive(&self, pid: &Pid) -> bool` -- the OTP `is_process_alive/1`
    / `global:where/1` liveness gate. A local pid reports its live state; a
    non-local pid returns `true` (the owning node is authoritative for remote
    liveness), matching `Node::is_process_alive`.
  - `is_local_pid(&self, pid: &Pid) -> bool` -- the local/remote classification
    a host needs to route a `send`; OTP's `node(Pid) =:= node()` (an implementor
    may additionally compare creation to reject a stale incarnation).

- **Timers** -- *landed as default-unsupported ops* (Resolved
  question 3). `start_timer` / `cancel_timer` surface the
  gen_server-timeout and supervisor `try_again_restart` back-off needs.
  Both are default-implemented to `TimerError::Unsupported`, so a
  substrate with no wheel inherits them unchanged; a substrate that
  hosts a wheel overrides them. Signed below in the spawn-request-reply
  op group; the contract and delivery model are in the
  [timer design note](#timers-two-ops-no-event-variant-default-unsupported).

- **gen_call reply** (non-blocking):
  - `reply_gen_call(&mut self, envelope: &GenCallEnvelope, reply: Term)
    -> Result<(), Self::Error>`. Deferred replies are caller-controlled
    (ADR 0023): a worker thread hands the `Send` `GenCallEnvelope` back to the
    owning thread, which replies via this `&mut self` op. No `Send + Sync` node
    reply handle is on the trait -- the ADR-0023 `NodeReplyHandle` mechanism was
    superseded by the event model (ADR 0035; a host has `&mut` in its drive
    loop, so it replies directly).

- **Inbound spawn-request reply** (non-blocking; added by the
  `erly-erpc-host-blocking` retrofit, ADR 0035):
  - `reply_spawn_request(&mut self, request_ref: &Ref, requester: &Pid,
    response: SpawnResponse) -> Result<(), Self::Error>` -- answer an inbound
    `SubstrateEvent::SpawnRequest` by ref (accept with the spawned pid, or
    refuse), routing the reply to `requester`. The substrate owns the stashed
    reply context; the host owns the accept/refuse decision. The inbound
    counterpart of `reply_gen_call`'s outbound reply. `requester` is the pid the
    host already holds as `request.from`: OTP's reply control frame is
    `{DOP_SPAWN_REPLY, Ref, To, Flags, From}` (`erts/emulator/beam/dist.c`
    `erts_dsig_send_spawn_reply`, `To` sourced from `parent_id` in
    `erl_process.c` `erl_create_process`), and `To` -- the requester the
    reply routes back to -- is **not** recoverable from `request_ref` alone. A
    stash-free substrate (a foreign scheduler that surfaces the event without an
    out-of-band slot keyed by ref) needs it to build the frame, or the
    requester's `receive {spawn_reply, Ref, ...}` hangs; a substrate that stashes
    the requester alongside the ref (the native `Node` drivers, which must keep
    it for the deferred-reply timeout sweep that has no host call) may treat its
    own copy as authoritative -- the two are the same pid.
  - `request_apply(&mut self, device: Pid, token: u64, module: Atom,
    function: Atom, args: Vec<Term>) -> Result<(), Self::Error>` -- the VM-apply
    trampoline (fire-and-forget). Evaluate `catch module:function(args)` and
    re-deliver the outcome to `device` as an apply-result message carrying
    `{token, result}` (the value, or `{'EXIT', Reason}` on a raise -- mirrors
    OTP `catch`). Lets the native file device's `get_until` loop
    (`io_lib:get_until` driving an arbitrary tokenizer such as `erl_scan:tokens`)
    yield its single loaded-bytecode apply step to a VM-backed substrate without
    forking the tokenizer. Must not block; one apply outstanding per device. Only
    a substrate that hosts a BEAM VM (the caller, a test mock) can honour it; a
    Rust-side participant with no VM (`erly-node-blocking`, `erly-node-tokio`)
    returns a typed error, and is never driven with a `get_until` request. The
    re-delivery wire shape `{'$file_io_apply_result', Token, Result}` is built by
    `erly-file-host-core`'s `apply_result_message` so every substrate agrees.
  - `start_timer(&mut self, owner: Pid, dest: Pid, after_ms: u64, msg: Term,
    wrapped: bool) -> Result<Ref, TimerError<Self::Error>>` and
    `cancel_timer(&mut self, owner: Pid, r: &Ref) -> Result<Option<u64>,
    TimerError<Self::Error>>` -- the timer contract. A fired timer delivers as
    an **ordinary `SubstrateEvent::Message`** (`{timeout, Ref, Msg}` when
    `wrapped`, the bare `Msg` otherwise), NOT a new event variant -- one
    delivery channel, no special case, so the trait stays sans-io and the wheel
    + monotonic clock live entirely substrate-side. `cancel_timer` returns the
    milliseconds left, or `None` when the timer had already fired / been
    cancelled / never existed -- OTP `erlang:cancel_timer/1`'s `false`
    (`erts/emulator/beam/erl_hl_timer.c` `return_info`: `am_false` iff
    `time_left < 0`). Both are **default-implemented** to
    `TimerError::Unsupported`, so a substrate with no wheel inherits them
    unchanged; see the [timer design note](#timers-two-ops-no-event-variant-default-unsupported).

- **The `SubstrateEvent` delivery model (as a contract, not a `recv`).**
  The host consumes events the *driver feeds in*: `Message(Term)`,
  `Exit { from, reason }`,
  `MonitorDown { ref_, target: MonitorDownTarget, reason }` (the typed
  `Object` -- `Pid` or `{Name, Node}` -- per
  `erl_proc_sig_queue.c:4946-4960`),
  `GenCall { envelope }`, `Cast { msg }` (pre-stripped `'$gen_cast'`
  envelope, symmetric with `GenCall`), `SysCall { from_pid, tag, message }`,
  `SpawnRequest { request }` (inbound `SPAWN_REQUEST`, answered by
  `reply_spawn_request`; ADR 0035), `NodeUp(NodeName)`, and
  `NodeDown { node, reason }`. `NodeDown`'s
  `reason` is a substrate-neutral `Term`: the Node driver maps its typed
  `NodeDownCause` onto a term so the host stays decoupled from any one
  substrate's error model. The trait specifies the *event type* the host
  handles; it does NOT own a blocking `recv` that produces them. The
  caller's loop produces events (by blocking, awaiting, or yielding on
  its own substrate) and hands them to the host's `handle_event`. This is
  the load-bearing line: keeping the wait in the driver is what lets one
  sync trait serve all three runtimes.

  *Extension log (each addition recorded with the host that drove it),
  all **driven by the `erly-genserver-blocking` retrofit** (ADR 0034
  pilot):*
  - `SubstrateEvent::SysCall` joined the enum, and `SystemMessage` (the
    decoded sys-protocol message it carries) was lifted here from
    `erly-node-blocking`: the gen_server host answers `sys:get_state` /
    `sys:get_status` etc., so it needs the sys inbound on the
    substrate-neutral event. `SystemMessageHandler` / `SystemMessageKind`
    (Node config / event-classifier types) stayed in `erly-node-blocking`.
    The `SystemMessage::Debug(DebugCmd)` arm covers the `sys.erl` debug
    family (`trace`/`log`/`log_to_file`/`statistics`/`no_debug`/`install`/
    `remove`) per `sys.erl:1025-1070` so a host that opts in answers the
    whole `sys:` API surface, not just state / status / suspend.
  - `SubstrateEvent::Cast { msg }` joined the enum symmetric with
    `GenCall { envelope }`: the substrate pre-strips the `'$gen_cast'`
    envelope so substrate-generic hosts (`erly-genserver-*`) consume the
    inner payload directly instead of repeating the one-tag match in every
    implementation. Fire-and-forget per OTP `gen_server:cast/2`; no reply
    contract.
  - `terminate_local` joined the trait (the spawn-op group above): the
    gen_server host's OTP-faithful `gen_server:init_it/6` init-failure
    path frees the spawned process slot, which the substrate-neutral trait
    was missing. The seam ADDs the coarse per-lifecycle op a real host
    forces rather than dropping the behavior onto callers.

  *The `erly-supervisor-host-blocking` retrofit (ADR 0034, second host) forced
  NO new trait or `SubstrateEvent` extension.* Despite being "the hard one"
  (its synchronous shutdown blocked on a `Mailbox::recv`), the resolution was a
  caller-side state-machine inversion -- send the exit via the existing
  `exit` op, record the awaited child, complete on the fed-in
  `SubstrateEvent::MonitorDown` -- composing only ops already on the seam
  (`exit` / `monitor` / `demonitor` / `spawn_local`) and events already in the
  enum (`MonitorDown` / `Exit`). This is a positive signal for the seam: the
  hardest blocking-wait host needed no new substrate surface, only a different
  *shape* of the host's own logic. The deadline/clock the `Timeout` escalation
  needs lives in the driver, not the trait (consistent with timers being
  deferred, Resolved question 3).

  *The `erly-pg-host-blocking` retrofit (ADR 0034, third host) also forced NO new
  trait or `SubstrateEvent` extension.* Two surfaces a naive read expected to
  need additions did not: (1) local-pid enforcement (`node(Pid) =:= node()`)
  needs the host's node name, but the host compares against its own
  substrate-allocated pid's node (`self_pid.node()`) rather than a node-name
  accessor on the trait; (2) the `MonitorDown` departure handler performs no
  substrate op, because a fired monitor is already consumed at the substrate.
  The host composes only `spawn_local` / `monitor` / `demonitor` and the
  `MonitorDown` event.

  *The `erly-global-host-blocking` retrofit (ADR 0034, fourth host) drove the
  first post-pilot extension: two read-only node-state queries,
  `is_process_alive` and `is_local_pid`.* The local `global` registry gates
  registration / lookup / send on OTP `global:where/1` liveness
  (`is_process_alive`) and routes a `send` by local/remote classification
  (`is_local_pid`). Neither composes from the existing ops -- both are node-state
  the host queries, not state-machine shape it can invert (unlike the
  supervisor) and not derivable from its own pid (unlike pg, which has a
  self_pid; the global host holds none -- it is a pure registry). They are
  coarse, non-blocking, OTP-faithful, and trivially answerable by a foreign
  substrate (the caller checks its process table / node identity), so they fit the
  trait's character. *(Alternative weighed and rejected for `is_local_pid`: a
  bare `SendTarget::Pid(pid)` that lets the substrate route local-vs-remote
  internally -- `Node::send` already recomputes that from the pid -- would dodge
  the method. Rejected because `SendTarget` is shared verbatim by all four hosts
  (Open Question 1); reshaping it to dodge one host's one query is the larger
  change. Revisit if a second host wants substrate-side pid routing.)* The
  seam's taken extensions are now: `SysCall` + `terminate_local` (gen_server
  pilot), `is_process_alive` + `is_local_pid` (global host).

  *The `erly-erpc-host-blocking` retrofit (ADR 0035, fifth host) drove the
  largest extension: an entire inbound sub-protocol.* erpc is coupled to the
  `SPAWN_REQUEST` path -- decode the request, decide accept/refuse, reply -- none
  of which was on the seam. It crosses now as an **event**:
  `SubstrateEvent::SpawnRequest { request: Box<SpawnRequest> }` carries the
  fully-decoded request, and `reply_spawn_request(&Ref, &Pid, SpawnResponse)`
  answers it by ref, routing the reply to the requester pid (`request.from`,
  OTP's `DOP_SPAWN_REPLY` `To`, unrecoverable from the ref alone so a stash-free
  foreign substrate can build the reply frame). The value types
  `SpawnMfa` / `SpawnOpts` / `SpawnRequest` / `SpawnResponse` were lifted here
  (the `SendTarget` precedent). This replaced `erly-node-blocking`'s synchronous
  `SpawnHandler` install with the event model; the public `SpawnHandler` /
  `SpawnDecision` API was deleted (ADR 0035). Unlike the prior four hosts'
  small additions, this is a whole protocol direction the seam now models -- the
  inbound counterpart of `reply_gen_call`'s outbound reply.

  *The `erly-node-tokio` retrofit forced NO new trait method or `SubstrateEvent`
  variant.* `erly-node-tokio` now implements `NodeSubstrate` on
  `NodeSubstrateGuard<'a>` (a `tokio::sync::MutexGuard<'a, NodeCore>` wrapper)
  and adopts the event model (dropping its own `SpawnHandler` / `SpawnDecision` /
  `NodeReplyHandle` / `NodeConfig::spawn_handler`). The sync trait served the
  `Arc<Mutex<NodeCore>>` async node unchanged -- the caller awaits the lock in
  `Node::substrate()` and then calls sync ops on the guard. This closes the
  temporary blocking/tokio asymmetry the ADR 0035 Consequences section flagged,
  and is the strongest seam-validation signal to date: the sync trait predicted
  by the de-risking spike held against a real async node, not just the blocking
  node and the stub. Contract test: `crates/erly-node-tokio/tests/substrate.rs`.

- **Owned value types** not already in `erly-symbols` / `erly-etf`:
  `SendTarget`, `LinkTarget`, `MonitorDownTarget` (typed `'DOWN'` Object;
  see below), `GenCallEnvelope` / `GenCallTag` -- lifted here as the
  canonical home and re-exported by `erly-node-blocking` so a single
  definition serves the trait and every implementor without an identity
  fork (ADR 0004; Resolved question 1). Plus `SpawnOptions`
  (substrate-neutral spawn options; `trap_exit` is the universal OTP
  concept a substrate maps to its native mailbox options), `SubstrateEvent`
  (the driver-fed inbound event above), `SystemMessage` (the decoded
  sys-protocol message `SubstrateEvent::SysCall` carries, lifted from
  `erly-node-blocking` for the genserver retrofit) and its `DebugCmd` /
  `LogCmd` / `LogToFileCmd` / `StatsCmd` payload enums, the inbound
  spawn-request types `SpawnMfa` / `SpawnOpts` / `SpawnRequest` /
  `SpawnResponse` (carried by `SubstrateEvent::SpawnRequest` and
  `reply_spawn_request`, lifted from `erly-node-blocking` for the erpc
  retrofit, ADR 0035). `SpawnRequest::group_leader` carries the dedicated
  control-tuple group-leader pid; `SpawnOpts` carries the opts-list
  flags (`link`, `monitor`) plus structured OTP-known option keys
  (`priority`, `async_dist`, `message_queue_data`, heap and scheduler
  knobs, `reply`, `reply_tag`, and tuple-form link / monitor options),
  with unrecognized or malformed option terms preserved in `other`.
  `SpawnOpts::improper_tail` carries the non-`nil` tail when the peer
  sent an improper opts list (or an `Opts` field that was not a list);
  every other field is then empty, matching OTP, which discards its
  parse at the tail and answers `badopt`
  (`erts_parse_spawn_opts` returns `1`,
  `erts/emulator/beam/erl_process.c:12425-12427`; `dist.c:2931-2935`
  folds that into the reply). A host wanting that parity replies
  `SpawnResponse::refused` with `badopt` when it is `Some`. The
  sys-message helpers:
  - `SystemMessageEnvelope` -- the decoded envelope returned by
    `try_decode_system_message`; carries the from-pid, tag, and the
    decoded `SystemMessage` payload. The return-type carrier that
    `SubstrateEvent::SysCall` unpacks from a raw `Term`.
  - `try_decode_system_message(message: &Term) -> Option<SystemMessageEnvelope>`
    -- attempts to decode a `Term` as a sys-protocol message (the
    `{system, From, Request}` OTP envelope). Returns `None` if the
    term does not match the sys shape. Used by `erly-node-blocking`
    and `erly-node-tokio` to classify inbound messages before feeding
    them as `SubstrateEvent::SysCall` events.
  - `classify_system_message(request: Term) -> SystemMessage` -- decodes
    the inner `Request` term from a sys message into a typed
    `SystemMessage` variant (`GetStatus`, `GetState`, `Resume`,
    `Suspend`, etc.). `{debug, What}` envelopes route into a typed
    `DebugCmd` per `sys.erl:debug_cmd/2` (`sys.erl:1025-1070`). Available
    to callers that have already unpacked the outer envelope.
  - `try_strip_gen_cast(message: Term) -> Result<Term, Term>` -- the
    cast-side companion of `GenCallEnvelope::try_from_term`. Returns
    `Ok(Msg)` for a `{'$gen_cast', Msg}` envelope (`gen.erl:240-340`,
    `gen_server.erl:cast/2`) and `Err(message)` -- the term unchanged --
    for anything else. The driver-side bridges in `erly-node-blocking`
    and `erly-node-tokio` call it on plain `Message` events so
    substrate-generic hosts see a typed `SubstrateEvent::Cast` rather
    than the raw envelope. Consumes the term and moves the payload out:
    every caller already owns the message and needs it back on the
    non-cast path, which is why the return is `Result<Term, Term>`
    rather than `Option<Term>` -- the borrowing shape deep-copied the
    whole cast payload on every message.
  - `monitor_target_to_term(target: &MonitorTarget, node: &NodeName) -> Term`
    -- encodes a `MonitorTarget` to its dist wire-format `Term` (pid
    for `Process`, `{name, node}` 2-tuple for named targets). Used by
    `erly-node-blocking` when constructing the dist `MONITOR_P` message
    payload. The named path clones the atom retained by `NodeName`, so
    this conversion does not allocate or revalidate the node identity.
    Lives here alongside the other value-type helpers so the encoding is
    substrate-neutral and importable without a dep on the blocking node
    crate.
  - `monitor_target_to_down_target(target: &MonitorTarget, node: &NodeName)
    -> MonitorDownTarget` -- companion of `monitor_target_to_term` for
    the typed-event path. `MonitorTarget` is local-only (its `Name`
    variant carries no node); a fired monitor's `Object` needs the
    monitored entity's node, which this helper threads in.
  - `MonitorDownTarget` -- the typed `Object` of a `'DOWN'` signal:
    `Pid(Pid)` for a pid-target monitor, `Name { name, node }` for a
    name-target monitor per `erl_proc_sig_queue.c:4946-4960` and
    `erlang.erl:4546-4560`. Replaces the prior raw `Term` shape on
    `SubstrateEvent::MonitorDown.target` so callers pattern-match the
    two cases without re-decoding the wire tuple. `to_term()` renders
    back to the wire `Term` for inclusion in the canonical
    `{'DOWN', MonitorRef, process, Object, Reason}` 5-tuple.
  - `try_from_down_object(object: &Term) -> Option<MonitorDownTarget>`
    -- decode the wire `Object` to the typed enum; returns `None` for
    any malformed shape (fail-loud per the project's decoder discipline,
    rather than fabricating a typed value from a wrong wire shape). The
    named path validates and retains the decoded node atom rather than
    allocating another copy of its string.

### Out of scope

- **Any waiting primitive** (out-of-domain, the whole point). No
  `recv`, no `poll(timeout)`, no `await`, no `select`. Waiting is the
  driver's job; the trait is non-blocking by construction. A host
  operation that genuinely needs to wait inside the trait is the
  signal to revisit the seam (the spike exists to surface this before
  the fleet commits).
- **The VM / scheduler hot path** (out-of-domain). Instruction
  dispatch, the reduction loop, term packing, GC -- those never cross
  this seam. The substrate impl may *charge* reductions inside an op,
  but the loop itself is the caller's, untouched.
- **Wire encoding / dist protocol** (out-of-domain; that is
  `erly-erldist` and the Node crates). The trait is above the wire:
  `send` takes a `SendTarget` + `Term`, not bytes.
- **Outbound peer management** (`connect` / `disconnect` / pool
  reconnect) (out-of-domain). Establishing peer connections is a Node
  concern, not a host-service-logic concern; the host operates over
  already-connected peers the substrate exposes.
- **`async` trait variants** (out-of-domain per ADR 0034's
  alternatives): an async `NodeSubstrate` would force a function-colour
  split and defeat the cooperative-scheduler caller. One sync trait.
- **Salsa, tokio, threads** (ADR 0002 / 0003 -- sans-io trait crate).

## Design notes

### Why one sync trait, not an async family

The adapter tier (`erly-erldist`) needs the `trait-variant`
sync-vs-async split because *its* operations (`send` / `poll` over a
socket) intrinsically wait on I/O. `NodeSubstrate` operations do not
wait: they are state mutations against an in-process structure. The
only thing that waits is the caller's outer loop, and that loop is the
caller's own code, not a trait method. So the function-colour problem
never arises here, and a single sync trait is correct for the blocking,
tokio, and yielding drivers alike. This is the core asymmetry between
this crate and `erly-erldist`'s adapter traits.

### Generic, not `dyn` (but object-safe where cheap)

Host crates take `&mut impl NodeSubstrate` (or `S: NodeSubstrate` on the
host struct), monomorphizing to the same code the concrete `&mut Node`
path compiles to today -- zero dispatch overhead. The associated `Mailbox`
type makes full object-safety awkward,
so the default consumption form is generic. Where a `dyn`-able subset is
cheap and useful it can be exposed, but the trait is not contorted for
object-safety: the ops are coarse enough that even `dyn` would be lost
in allocation / term-copy noise, so generics are the no-compromise
default.

### Single-threaded on the owning thread

Every op is called single-threaded on the substrate-owning thread,
matching both `erly-node-blocking`'s `!Send` `Rc<RefCell<…>>` model and
the caller's single-scheduler-per-node model. The trait therefore forces no
locking the concrete path did not already pay. Deferred replies are
caller-controlled (ADR 0023): a worker thread hands the reply back to the
owning thread (the `Send` `GenCallEnvelope` for a gen_call, or a spawn-request
ref) which replies via the `&mut self` op. No `Send + Sync` node reply handle is
needed -- the ADR-0023 `NodeReplyHandle` mechanism was superseded by the event
model (ADR 0035).

### Timers: two ops, no event variant, default-unsupported

The timer surface adds exactly **two** ops and **zero** new
`SubstrateEvent` variants. The design turns on three decisions:

- **A fired timer is an ordinary message.** It reaches the destination
  through the same `SubstrateEvent::Message` seam that already carries
  `!` and gen_call traffic -- `{timeout, Ref, Msg}` for a
  `start_timer`-shaped (`wrapped`) timer, the bare `Msg` for a
  `send_after`-shaped one. No `SubstrateEvent::TimerFired`: one delivery
  channel, no special case, and the trait stays sans-io because the wheel
  and the monotonic clock live entirely substrate-side. The trait only
  **names** the contract; it owns no engine (the caller already ships a
  complete per-scheduler `TimerWheel`, and the two ops travel its
  existing `HostOp` push/drain path to the owner's home-scheduler wheel).

- **Both ops are default-implemented to `TimerError::Unsupported`.**
  Unlike the other fallible ops, the timer ops return
  `TimerError<Self::Error>`, not `Self::Error` directly. The reason is
  mechanical: a **default** trait method cannot mint a `Self::Error`
  value (the associated type is opaque to the trait), so the "no engine"
  arm lives in a small wrapper -- `TimerError::Unsupported` -- that every
  substrate's error composes into for free, while a substrate that *does*
  host a wheel surfaces its own failures through `TimerError::Substrate`.
  This is a deliberate departure from `request_apply` (a *required* op
  where each non-VM impl hand-returns its own `ApplyUnsupported` variant):
  timers land as an **additive amendment**, so a default keeps every
  existing impl -- `erly-node-blocking`, `erly-node-tokio`, the
  conformance stub, and the caller's the caller substrate -- compiling
  unmodified. Errors-as-values at the boundary: a caller that needs
  timers probes `is_unsupported()` and falls back rather than crashing.

- **`cancel_timer`'s read-back follows OTP.** `Some(remaining_ms)` for a
  still-armed timer, `None` when it had already fired / been cancelled /
  never existed -- OTP `erlang:cancel_timer/1`'s single `false`
  (`erts/emulator/beam/erl_hl_timer.c` `return_info` returns `am_false`
  iff `time_left < 0`). `None` is therefore both the
  "cancelled-after-fire" and the "unknown-ref" answer.

The conformance battery's `run_timers` scenario
(`timer_ops_report_support_consistently`) asserts the cross-substrate
contract through return values -- a substrate is timer-capable on both
ops or neither -- and tolerates unsupported substrates (the real nodes
report `Unsupported`; the timer-capable stub reference proves the
supported path). The delivery / cancel-timing / cancel-after-fire
semantics are exercised against the stub's deterministic wheel in
`erly-node-substrate-conformance`'s `tests/timer_delivery.rs`.

**Follow-on (LANDED in `erly-genserver-core`):** the caller half --
wiring `{noreply, State, Timeout}` / `{reply, Reply, State, Timeout}` /
`{ok, State, Timeout}` onto these two ops (arm a wrapped timer to self on
return, cancel on the next delivered event, filter a stale timeout message
by ref) -- shipped as `erly-genserver-core`'s `Timeout` / `TimeoutTimer`
(`src/timeout.rs`); see `docs/crates/erly-genserver-core.md`. Observable
semantics match OTP's receive-after formulation; the fidelity note (OTP's
form consumes no ref) lives in that module's docs. The **client-side**
`gen_server:call` timeout is *not* an `erly-genserver-core` concern: that
crate is the server callback model, and OTP's `gen:call` client waits on a
monitor + its own `receive ... after Timeout` (a runtime wait primitive),
not a self-armed wheel timer -- so it is not wired onto these two ops.

### Relationship to `erly-node-blocking`'s public surface

The operation surface is a near-mechanical lift of
`erly-node-blocking`'s `impl Node { … }` methods (`local_pid`,
`register_name`, `subscribe`, `send`, `monitor`, `link`, `exit`,
`reply_gen_call`) onto trait methods, plus the
spawn / timer extensions ADR 0031 already flags as "Required Node API
extensions." The Node crates' `impl NodeSubstrate for Node` is thin
because **most** operations already exist on today's surface (the sends,
monitors, links, exit, register/whereis, `reply_gen_call`,
and the `local_pid` / `local_ref` / `allocate_client_pid`
allocators). The genuinely **new** Node surface is small:
`spawn_local` / `spawn_local_named` (today only the lower-level
`local_pid` + `register_name` exist; `erly-genserver-blocking` already
names `spawn_local_named` as a needed extension) and
`start_timer` / `cancel_timer` (not on the Node surface yet at all).
These land as Node API extensions when the first host needs them.

## Definition of done for v0.1

This is a trait-definition crate; the readiness criteria differ from a
codec or I/O client crate. The standard "BIF methods round-trip via mock
adapter" shape does not apply here.

- **Trait surface complete and stable.** The `NodeSubstrate` trait
  defines the full operation set the v0.1 host fleet calls: identity
  allocation (`local_pid`, `local_ref`), spawn
  (`spawn_local`, `spawn_local_named`, `terminate_local`), send,
  monitor / demonitor, link / unlink, exit, name registry
  (register / unregister / whereis), gen_call reply
  (`reply_gen_call`), spawn-request reply (`reply_spawn_request`),
  and node-state queries (`is_process_alive`, `is_local_pid`). Value
  types in scope -- `SendTarget`, `LinkTarget`, `MonitorDownTarget`
  (typed `'DOWN'` Object), `GenCallEnvelope`, `GenCallTag`,
  `SpawnOptions`, `SubstrateEvent`, `SystemMessage` (and the
  `DebugCmd` / `LogCmd` / `LogToFileCmd` / `StatsCmd` payload enums),
  `SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse` -- are
  lifted here and re-exported by the Node crates (ADR 0004; no
  identity fork).
- **All three `NodeSubstrate` implementations pass the conformance
  battery.** `erly-node-substrate-conformance::run_all` (driven via
  `tests/cross_substrate.rs`) passes against both the real
  `erly-node-blocking::Node` and the foreign-scheduler stub.
  `erly-node-blocking/tests/substrate.rs` and
  `erly-node-tokio/tests/substrate.rs` each pass direct contract
  tests against their respective substrates.
- **Compile-time trait-shape guard.** The doc-test on `NodeSubstrate`
  in `src/substrate.rs` pins the synchronous trait surface; a future
  edit that adds `recv` / `async fn` to the trait fails the doc-test.
- **No ADR-0008 differential oracle** -- this crate has no wire or
  format surface. The correctness contract is the conformance battery
  above.
- **`cargo doc -p erly-node-substrate --no-deps` clean** -- all pub
  items documented, no missing-docs warnings.
- All five workspace gates green.
- Scope-doc Status = `ready (v0.1)`, roadmap row updated in
  `docs/design/02-roadmap.md`.

## Performance budget

**Workload.** Coarse per-message / per-lifecycle operations: one call
per spawn, per monitor, per message reply. Realistic N per second is
bounded by process / message throughput, not by this trait.

**Budget.** Effectively nil overhead (ADR 0034). Built as generics it
monomorphizes to the concrete-`Node` code; even `dyn` would be lost in
the noise of process allocation and ETF term copying. No benchmark
earned at v0.1 (ADR 0015 deferred-with-trigger: a measured per-op
dispatch cost that shows up against a realistic host workload).
Inbound spawn-option parsing matches borrowed atom names directly,
without allocating a temporary key string per option.

## Test strategy

This is a trait-definition crate; its correctness is exercised by its
implementors and the de-risking spike (ADR 0034):

- **The spike's minimal foreign-scheduler stub** -- an in-memory
  `NodeSubstrate` impl with a process table, a recorded op log, and a
  target-pid -> monitor-ref map (`monitor_ref`, so a foreign-driver test can
  feed a ref-precise `MonitorDown` for a child whose ref the host allocated
  internally) -- a BYO-substrate runtime shape in miniature, lives in
  `erly-node-substrate-conformance` as the canonical "BYO-runtime" reference impl. One trivial gen_server host
  (`EchoHost`) driven by both that stub and `erly-node-blocking`'s real
  impl, unchanged, proves the abstraction
  (`erly-node-substrate-conformance/tests/cross_substrate.rs`). The
  `erly-node-blocking` side also has a direct contract test driving a real
  `Node` through the trait (`erly-node-blocking/tests/substrate.rs`).
  The `erly-node-tokio` side has an equivalent contract test driving
  `NodeSubstrateGuard` through the same surface
  (`erly-node-tokio/tests/substrate.rs`).
- **Compile-time guarantees**: a doc-test on `NodeSubstrate` pins the trait
  shape (the synchronous signatures) so a future edit that sneaks a `recv` /
  `async fn` onto the trait fails the doc-test, not just review.
- **Inline `decode_gen_call_tag` tests** (`src/value_types.rs`):
  `GenCallTag` bare mref, alias cons-cell, and
  `gen_server:multi_call/4` nested alias/monitor encoding shapes;
  non-matching atom, wrong-arity tuple, and improper-list rejection.
  These are the load-bearing coverage for the distinct OTP encoding
  shapes that `GenCallEnvelope::try_from_term` (and every substrate host
  handling `$gen_call`) relies on.
- No ADR-0008 differential oracle: this crate has no wire or format
  surface to differentially test. The wire fidelity lives in the Node
  crates and the codec crates beneath them.

### Planned: a cross-substrate behavioural differential (the conformance suite)

The OTP process rules (exit / link / monitor / `trap_exit`) are implemented
independently by every `NodeSubstrate` implementor and are deliberately NOT
shared -- extracting an effects-core was researched against a custom BEAM VM
and declined (the rules are inseparable from each substrate's representation;
see `docs/by-design.md` "Why isn't the OTP process semantics shared between
`erly-node-blocking` and `erly-node-tokio`"). Because the rules cannot be
unified, the conformance mechanism for the family is a *behavioural
differential*: drive an identical scenario battery through each `impl
NodeSubstrate` and assert identical observable outcomes. This is the executable
spec of the trait, and the only structural guard against the implementations
drifting (a `normal`-from-link drift bug already shipped on the tokio side and
was caught only by review). The differential is the top design follow-up in
`plan.md`: extend the spike's `differential.rs` to the exit/link/monitor surface,
add the tokio node as a subject, factor the scenarios as a reusable battery so
a caller can run them post-v0.5, and graduate it out of the `-spike` crate.

## Runtime stance

Sans-io. No threads, no async executor, no I/O handles. A pure
abstraction boundary over `erly-symbols` identity types and `erly-etf`
terms.

## Resolved questions

The three ADR-0034 open questions are settled by the seam buildout and the
de-risking spike (since graduated to `erly-node-substrate-conformance`):

1. **Canonical home for `SendTarget` / `GenCallEnvelope` / `LinkTarget`.**
   *Resolved: lifted here, re-exported by the Node crates.* The value
   types (`SendTarget`, `LinkTarget`, `GenCallEnvelope`, `GenCallTag`, plus
   `GenCallEnvelope::try_from_term`) now live in
   `erly-node-substrate::value_types`; `erly-node-blocking` `pub use`s them
   so existing caller import paths (`erly_node_blocking::SendTarget`,
   etc.) keep working unchanged. One canonical definition, no identity fork
   (ADR 0004). The node-internal `system`-message tag decoder and the
   `alias`-atom helper stayed in `erly-node-blocking` -- they are node
   implementation details, not part of the substrate contract.
2. **`Mailbox` as an associated type vs an event-feed callback.**
   *Resolved: both -- they are not exclusive.* `Mailbox` stays an
   associated type the host treats opaquely (the handle a spawned local
   pid owns), and the inbound side is the `SubstrateEvent` event-feed
   contract: the caller's drive loop reads its own substrate and feeds
   `SubstrateEvent`s into the host's event handler. The trait owns no
   `recv`. The spike's `EchoHost::handle_event(&mut S, SubstrateEvent)`
   confirmed this composes naturally over both `Node` and the stub.
3. **Timer-op placement.** *Resolved: landed as default-unsupported ops.*
   `start_timer` / `cancel_timer` ship on the trait with default
   implementations returning `TimerError::Unsupported`, so every existing
   substrate (`erly-node-blocking`, `erly-node-tokio`, the conformance stub)
   inherits them unchanged. A substrate that hosts a timer engine overrides
   the two ops; the caller-side wiring (gen_server `timeout` / supervisor
   `try_again_restart` back-off) landed in `erly-genserver-core`. See the
   [timer design note](#timers-two-ops-no-event-variant-default-unsupported)
   for the contract and delivery model.

The spike additionally settled the one thing it was built to surface:
**no host operation resisted the non-blocking-trait shape.** The
`EchoHost` (init + one `handle_call` + reply) ran byte-identical over both
the real `Node` and the foreign-scheduler stub, with all waiting left to
the driver. The seam holds; the host fleet can commit to it.
