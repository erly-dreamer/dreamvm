# rizer-node

Status: anticipated
Release: v0.1
Layer: 7 (see xtask layer map)
Dependencies: `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`, `rizer-erldist-blocking` (consumes the acceptor
flow added by the foundation buildout amendment),
`rizer-erldist-tls-blocking` (for `TlsServerConfig` re-export),
`rizer-dist-pool` (outbound peer management),
`rizer-cookie`, `rizer-epmd-blocking` (EPMD registration on
listener start)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default)

## What this crate is

The crate that lets a Rust process *participate* in a BEAM
cluster as a peer node rather than only initiating client
connections to it. A `Node` owns a TCP listener, an EPMD
registration, an outbound connection pool, a per-peer inbound
acceptor, a process registry, a mailbox manager, and the
protocol responders that BEAM peers expect any node to provide.
The consumer drives the whole thing via `poll(timeout)`,
matching the rest of the blocking foundation.

Two participation modes share the crate; configuration picks
which one a given node uses.

- **Mode B (hidden).** Connects to peers and accepts inbound
  connections, but advertises `DFLAG_PUBLISHED = 0`. The peer's
  `nodes()` does not list us. We do not participate in
  cluster-wide `global` or `net_kernel` protocols beyond
  registering our dist controller. Suitable for tools that need
  bidirectional message flow with named processes on real BEAM
  nodes (forensic probes, language servers, RPC clients that
  cannot live behind a single client connection) but do not want
  to show up as a cluster member.
- **Mode C (visible).** Advertises `DFLAG_PUBLISHED = 1`.
  Appears in `nodes()` on peers. Responds to `net_kernel` and
  `global` protocol messages with honest stubs -- the peer sees
  a real node that registers no names and joins no global
  consensus, but answers the protocol traffic well enough that
  its `global_name_server` does not log errors and its
  `net_kernel` does not consider us misbehaving.

This positions against the third mode the crate does *not*
provide: **Mode A (initiator-only client)**. A Rust process that
only needs to *call out* to a real BEAM node uses
`rizer-erldist-blocking::connect` directly and does not reach
for this crate. The line is "do you need to accept inbound dist
connections" -- if no, Mode A is the simpler answer.

This is a lifecycle-oriented crate per CLAUDE.md's "phase-9.5
crates whose value-add is *lifecycle* stay single-crate"
guidance. ADR 0017's sans-io / -live split does not apply -- the
value-add here is the lifecycle contract with the network and
with peer protocols, not BIF wrapping. The crate sits at the top
of the layer stack precisely because it composes everything
underneath into one node-shaped surface.

References (load-bearing OTP citations; the rest of the
ecosystem follows their lead):

- `DFLAG_PUBLISHED` at bit 0:
  `~/github/erlang/otp/lib/kernel/include/dist.hrl` -- the
  `?DFLAG_PUBLISHED` macro definition.
- Mandatory dflags for peer-OTP 26+:
  `~/github/erlang/otp/lib/kernel/include/dist.hrl`,
  the `MANDATORY_DFLAGS_25 / MANDATORY_DFLAGS_26` macros.
  `DFLAG_UNLINK_ID` and `DFLAG_V4_NC` joined the mandatory set
  in OTP 26 -- both **must** be advertised by the rizer node
  on the handshake. `DFLAG_UNLINK_ID` triggers the monotonic-
  unlink protocol (`DOP_UNLINK_ID` / `DOP_UNLINK_ID_ACK`,
  opcodes 35 / 36); `DFLAG_V4_NC` enables the 32-bit creation
  encoding used by `NEW_PID_EXT` / `NEWER_REFERENCE_EXT` /
  `V4_PORT_EXT`.
- `publish_flag/3` (the function that masks
  `DFLAG_PUBLISHED` in/out of the local flagset based on the
  hidden / visible decision):
  `~/github/erlang/otp/lib/kernel/src/dist_util.erl:148-158`.
  The `hidden` clause at lines 150-151 unconditionally sets
  the flag to 0; the non-hidden clause delegates to
  `net_kernel:publish_on_node/1`. The `DFLAG_NAME_ME` short-
  circuit at line 148 returns the dynamic-name flag instead of
  `DFLAG_PUBLISHED` when the peer requested a dynamic name;
  rizer-node does not request dynamic names (see Open question
  10).
- Inbound handshake flow:
  `dist_util.erl:202` (`handshake_other_started`) calling
  `recv_name` (line 209), `send_status` (224), `mark_pending`
  (224-366, the accept-or-reject decision point),
  `send_challenge` (228), `recv_challenge_reply` (236),
  `send_challenge_ack` (241).
- `net_kernel` `{dist_ctrlr, Ctrlr, Node, SetupPid}` handler
  (peer registers the dist controller after setup):
  `~/github/erlang/otp/lib/kernel/src/net_kernel.erl` -- the
  `handle_info({dist_ctrlr, ...}, ...)` clause. This is an
  **intra-node** message inside the peer's own VM (peer-side
  setup-process notifies peer-side net_kernel); rizer-node
  does not send or receive a `dist_ctrlr` envelope over the
  wire. The peer's `dist_ctrlr` registration happens entirely
  on the peer side once our handshake completes.
- `net_kernel` `{From, registered_send, To, Mess}` handler
  (`net_kernel.erl` `handle_info` clause): wire-level
  `REG_SEND` envelopes addressed to any registered atom on
  the peer flow through this clause when the receiver is
  net_kernel itself. The rizer-node net_kernel responder
  participates by **answering REG_SEND envelopes addressed
  to the atom `net_kernel`** from peers (our local responder).
- `net_kernel` `{From, badcookie, To, Mess}` disconnection:
  `net_kernel.erl` `handle_info({_, badcookie, _, _}, ...)`
  clause near the registered_send handler. Sent inside the
  peer when its dist receives bad-cookie traffic from us; not
  a wire message rizer-node emits.
- **`monitor_nodes` is emulator-side, not net_kernel-side.**
  `net_kernel.erl:468-481` documents that the feature moved
  into the emulator and is reached via the
  (intentionally-undocumented) `process_flag(monitor_nodes, _)`
  BIF. Subscriber state lives in the VM, not in
  `net_kernel`'s gen_server state. Net_kernel only emits the
  `nodeup` / `nodedown` notifications; the emulator handles
  subscription bookkeeping. Implication for rizer-node: when
  *we* are the peer being monitored, no `monitor_nodes` cast
  reaches us over the wire -- the peer's emulator-side
  bookkeeping is private to that peer. The Mode C
  `Participate` strategy answers our own outbound
  `nodeup` / `nodedown` deliveries to local subscribers
  (consumers using `Mailbox`); it does not implement the
  outbound emulator-side flag itself.
- `global` cluster-protocol cast clauses
  (`~/github/erlang/otp/lib/kernel/src/global.erl`):
  `init_connect` at lines 1163-1185, `lock_is_set` at 1192-1202,
  `exchange` at 1209-1218, `exchange_ops` at 1226-1249,
  `resolved` at 1256-1275, `new_nodes` at 1282-1286,
  `in_sync` at 1293-1308, `async_del_name` at 1311-1315,
  `async_del_lock` at 1317-1322, `lock_set` at 1324+. Wire
  encoding: each is a `gen_server:cast({global_name_server,
  Node}, Tuple)` -- under the dist protocol that becomes a
  `DOP_REG_SEND` with `To = global_name_server`, `Msg =
  {'$gen_cast', Tuple}`. The cast envelope shape is
  load-bearing for the global responder: it must extract the
  inner cast tuple from the `'$gen_cast'` wrapper before
  matching the phase. The five phases the scope doc enumerates
  cover the externally-initiated steady-state. `exchange_ops`
  is sent *from* a node's local resolver to its own
  `global_name_server` (intra-node), so we never receive it
  over the wire and do not stub it. `new_nodes`,
  `async_del_name`, `async_del_lock`, `lock_set` are received
  during steady-state global activity; `HonestStub` drops them
  silently per the same "we claim zero names" stance.
- `init_connect` wire shape:
  `~/github/erlang/otp/lib/kernel/src/global.erl:3015` -- the
  sender encodes
  `{init_connect, {?vsn, MyTag}, node(), {locker, _, Known,
  TheLocker}}` and casts it. `init_connect_ack` (line 1597
  handler; line 1853 sender) was introduced at
  `?verify_connect_vsn`; for OTP 26+ the peer **expects an
  ack** echoing `{init_connect_ack, OurNode, HisTag, MyTag}`
  before considering us pending. `HonestStub` instead
  short-circuits with `gen_server:cast({global_name_server,
  Peer}, {in_sync, OurNode, true})`, which removes us from
  the peer's `{pending, OurNode}` map at line 1302; the peer
  treats us as synced without going through the lock /
  exchange / resolved dance. The init_connect_ack path
  remains a deferred behaviour (Open question 11) if any peer
  surfaces that gates on it.
- `SPAWN_REQUEST` receive flow:
  `~/github/erlang/otp/erts/emulator/beam/dist.c:2884-3009`.
  Opcodes: 29 (`SPAWN_REQUEST`), 30 (`SPAWN_REQUEST_TT`), 31
  (`SPAWN_REPLY`), 32 (`SPAWN_REPLY_TT`). Validation steps
  per `dist.c:2912-2928`:
  - `Ref` must be external ref (`is_not_external_ref` rejects);
  - `From` must be external pid (`is_not_external_pid` rejects);
  - `GL` (group leader) must be a pid -- the check is
    `is_not_pid`, so local **or** external pids are accepted
    (the doc previously implied external-pid-only; verified
    against source);
  - `MFA` must be a 3-tuple where M / F are atoms and arity is
    a small int.
  Error atoms emitted on reply:
  - `badopt` (line 2935) when `erts_parse_spawn_opts` rejects;
  - `system_limit` (line 3003) when `erl_create_process` fails
    with `SYSTEM_LIMIT`;
  - `argument_list_decode_failure` (preloaded
    `erts_internal:dist_spawn_init/1` line 1065) when the
    argument list ETF decode fails on the spawned process side;
  - any user-supplied refuse reason atom from a custom
    `SpawnHandler::Refused { reason }` -- semantically
    equivalent to OTP's `noproc` / `error` / etc. but the
    consumer picks the atom.
  Validation failures that hit `invalid_message` (lines 2892,
  2913-2928, 3005) **tear down the dist connection** rather
  than reply -- the peer interprets the close as a protocol
  fault. rizer-node's SPAWN_REQUEST decoder treats wire-shape
  validation failures the same way: return
  `DecodeError::InvalidSpawnRequest` and surface a
  `PeerDisconnected { reason: Error(_) }` event.
  `SPAWN_REPLY` flags
  (`~/github/erlang/otp/erts/emulator/beam/dist.h:185-186`):
  `LINK = 1 << 0`, `MONITOR = 1 << 1`. When the consumer's
  `SpawnHandler` accepts, the reply flags are derived from
  the request's `SpawnOpts { link, monitor }` -- the spawning
  peer asked for link / monitor in the opts list, and the
  reply echoes which it got.
- Dist protocol opcodes for link / monitor / exit across nodes
  (`~/github/erlang/otp/erts/emulator/beam/dist.h:140-183`):
  `DOP_LINK = 1`, `DOP_SEND = 2`, `DOP_EXIT = 3`, `DOP_UNLINK = 4`,
  `DOP_REG_SEND = 6`, `DOP_GROUP_LEADER = 7`, `DOP_EXIT2 = 8`,
  `DOP_SEND_TT = 12`, `DOP_EXIT_TT = 13`, `DOP_REG_SEND_TT = 16`,
  `DOP_EXIT2_TT = 18`, `DOP_MONITOR_P = 19`, `DOP_DEMONITOR_P = 20`,
  `DOP_MONITOR_P_EXIT = 21`, `DOP_SEND_SENDER = 22`,
  `DOP_SEND_SENDER_TT = 23`, `DOP_PAYLOAD_EXIT = 24`,
  `DOP_PAYLOAD_EXIT_TT = 25`, `DOP_PAYLOAD_EXIT2 = 26`,
  `DOP_PAYLOAD_EXIT2_TT = 27`, `DOP_PAYLOAD_MONITOR_P_EXIT = 28`,
  `DOP_SPAWN_REQUEST = 29`, `DOP_SPAWN_REQUEST_TT = 30`,
  `DOP_SPAWN_REPLY = 31`, `DOP_SPAWN_REPLY_TT = 32`,
  `DOP_ALIAS_SEND = 33`, `DOP_ALIAS_SEND_TT = 34`,
  `DOP_UNLINK_ID = 35`, `DOP_UNLINK_ID_ACK = 36`,
  `DOP_ALTACT_SIG_SEND = 37`. The legacy `DOP_UNLINK`
  (opcode 4) is only used when the peer fails to negotiate
  `DFLAG_UNLINK_ID`; with the 26+ mandatory floor we always
  use `DOP_UNLINK_ID` / `DOP_UNLINK_ID_ACK`. Legacy
  `DOP_EXIT` / `DOP_EXIT2` (no payload) are deprecated in
  favour of `DOP_PAYLOAD_EXIT` / `DOP_PAYLOAD_EXIT2` when
  `DFLAG_EXIT_PAYLOAD` is negotiated; rizer-node accepts
  both forms inbound and emits the payload variants outbound
  when the negotiation succeeded. `DOP_ALIAS_SEND` /
  `DOP_ALTACT_SIG_SEND` are deferred (Open question 12).
- Pid / Reference wire format
  (`~/github/erlang/otp/erts/emulator/beam/external.h`):
  `NEW_PID_EXT = 'X' = 88`, `NEWER_REFERENCE_EXT = 'Z' = 90`,
  `V4_PORT_EXT = 'x' = 120`. The `creation` field is a u32
  on the wire under `DFLAG_V4_NC` (mandatory in OTP 26+).
  Per ADR 0012, rizer-node accepts `creation = 0` only for
  the initial pre-handshake state; once registered with EPMD,
  `creation >= 1` is required, and `creation >= 4` is the
  norm under `DFLAG_BIG_CREATION` (mandatory at the OTP 25
  floor). The valid ranges:
  - `creation = 0`: reserved for "uninitialised" identity;
    rejected on `NodeConfig` per ADR 0012.
  - `creation = 1, 2, 3`: legacy 8-bit creation values; EPMD's
    `ALIVE2_RESP` returns one of these for old peers. Under
    `DFLAG_BIG_CREATION` the value is widened to 32 bits and
    the legacy range is just the bottom three values of the
    new space.
  - `creation >= 4`: typical for OTP 23+ peers and what
    rizer-node emits; EPMD assigns a fresh creation on each
    `ALIVE2_REQ` registration, rolling through the range and
    wrapping.
  rizer-node trusts EPMD's assigned creation: the EPMD reply
  carries the value, and rizer-node uses it verbatim. If the
  consumer pre-supplies `creation` in `NodeConfig` (e.g.,
  for test fixtures), it overrides EPMD's value.
- Pid / Reference construction is satisfied by the existing
  `rizer_symbols::Pid::new(node, id, serial, creation)` and
  `rizer_symbols::Ref::new(node, creation, &[u32])` (creation
  >= 4 for `BIG_CREATION`-era nodes; creation = 0 surfaces as a
  config error per ADR 0012).

## Scope

A single `Node` handle, a `NodeConfig` for startup parameters, a
typed `NodeMode` / `GlobalStrategy` / `NetKernelStrategy` set
for behaviour selection, pluggable `SpawnHandler` and
`GlobalHandler` traits for consumer policy, a `Mailbox` for
inbound-message delivery to local pids, a `NodeEvent` stream for
poll-driven lifecycle reporting, and the typed errors. Everything
the crate does is reachable through that surface.

### Public surface

```text
pub struct Node {
    // owns:
    //   identity: NodeName + creation
    //   listener: TcpListener (bound on configured addr)
    //   epmd_registration: handle to the EPMD entry
    //   peer_pool: rizer_dist_pool::Pool<DistConnection>
    //   peer_inbound: HashMap<NodeName, AcceptedConnection>
    //   process_registry: ProcessRegistry
    //   named_processes: HashMap<Atom, Pid>
    //   mailboxes: HashMap<Pid, MailboxState>
    //   pending_events: VecDeque<NodeEvent>
    //   mode: NodeMode
    //   spawn_handler: Option<Box<dyn SpawnHandler>>
    //   global_strategy: GlobalStrategy
    //   net_kernel_strategy: NetKernelStrategy
}

pub struct NodeConfig {
    pub name: NodeName,                            // e.g. "rizer@host"
    pub cookie: String,                            // shared secret
    pub mode: NodeMode,
    pub bind: SocketAddr,                          // 0 = OS-assigned port
    pub epmd: rizer_epmd_blocking::ConnectOptions,
    pub creation: u32,                             // >= 4; 0 rejected
    pub spawn_handler: Option<Box<dyn SpawnHandler>>,
    pub global_strategy: GlobalStrategy,
    pub net_kernel_strategy: NetKernelStrategy,
    pub tls: Option<TlsServerConfig>,              // Some -> TLS listener
    /// Default policy used by `subscribe`. Defaults to
    /// `Unbounded` (OTP-faithful).
    pub mailbox_overflow_default: MailboxOverflowPolicy,
}

pub enum MailboxOverflowPolicy {
    /// Default: unbounded mailbox. Matches OTP semantics
    /// (`erl_message.c::queue_messages` does no bounds check;
    /// only an exiting receiver drops). Memory pressure is the
    /// consumer's problem; the peer will eventually feel TCP
    /// backpressure from us not reading fast enough (the
    /// `busy_dist_port` mechanism on the peer side handles
    /// propagation, gated by `erts_dist_buf_busy_limit` per
    /// `dist.c:3650`).
    Unbounded,

    /// Bounded with TCP-level backpressure. When any mailbox
    /// for the affected peer-connection reaches `high_water`
    /// messages, rizer-node stops reading from the underlying
    /// TCP socket. The TCP receive window fills, the peer's
    /// dist port crosses `erts_dist_buf_busy_limit` and reports
    /// `busy_dist_port` (per `dist.c:3650-3653`), peer-side
    /// senders are suspended by the BEAM. When we drain below
    /// `low_water`, reading resumes.
    ///
    /// Caveat: stopping reads affects the entire connection,
    /// not just one pid's mailbox. If peer X is flooding our
    /// pid A and we backpressure, peer X's messages to our pid
    /// B also stop arriving. Per-pid fairness would require
    /// message-priority routing not fit for v0.1.
    Backpressure { high_water: usize, low_water: usize },

    /// Bounded with subscription death. When the mailbox
    /// exceeds `max`, the subscription is terminated: linked
    /// peers receive EXIT signals with `reason`, monitors fire
    /// DOWN with `reason`. Analogous to OTP's `max_heap_size`
    /// mechanism with `kill = true` (per
    /// `erlang.erl:8131-8141` -- runtime sends an untrappable
    /// exit signal `kill` to the process when the limit is
    /// reached). The `Mailbox` handle becomes dead-letter;
    /// future `try_recv` / `recv` calls return
    /// `Err(MailboxError::Killed)`.
    KillSubscription { max: usize, reason: Term },
}

pub enum NodeMode {
    Hidden,                                        // DFLAG_PUBLISHED = 0
    Visible,                                       // DFLAG_PUBLISHED = 1
}

pub enum GlobalStrategy {
    /// Respond to init_connect with immediate in_sync claiming
    /// zero names. Silently drop subsequent global protocol
    /// messages. The default.
    HonestStub,
    /// Refuse global protocol participation: do not respond to
    /// init_connect. Peers will time out and treat us as a
    /// non-participant. Closer to Mode B's spirit.
    Refuse,
    /// Consumer-supplied handler (advanced; rare).
    Custom(Box<dyn GlobalHandler>),
}

pub enum NetKernelStrategy {
    /// Respond to peer-initiated net_kernel REG_SEND probes
    /// (e.g. a peer's diagnostic tooling asking about our
    /// nodes() view) with stubs reflecting our actual peer
    /// registry. The default for Mode C. Note: monitor_nodes
    /// subscription is emulator-side on the peer
    /// (net_kernel.erl:468-481), so no monitor_nodes cast
    /// reaches us over the wire -- we participate in the
    /// outbound nodeup/nodedown deliveries to our own local
    /// Mailbox subscribers, not in the peer's subscription
    /// bookkeeping.
    Participate,
    /// Minimal: ignore peer-initiated net_kernel queries
    /// beyond what the handshake already settles. Suitable
    /// for Mode B. (The peer's dist_ctrlr registration is
    /// intra-node on the peer -- it does not appear on the
    /// wire, so neither strategy "registers" it from our
    /// side.)
    Minimal,
}

impl Node {
    /// Start a node: bind listener, register with EPMD, begin
    /// accepting. Returns the configured handle ready for poll.
    pub fn start(config: NodeConfig) -> Result<Node, NodeError>;

    // -- Identity --
    pub fn name(&self) -> &NodeName;
    pub fn creation(&self) -> u32;
    pub fn listen_addr(&self) -> SocketAddr;

    // -- Identity allocation --
    pub fn local_pid(&mut self) -> Pid;
    pub fn local_ref(&mut self) -> Reference;

    // -- Named processes --
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError>;
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError>;
    pub fn whereis(&self, name: &Atom) -> Option<Pid>;
    pub fn registered_names(&self) -> Vec<Atom>;

    // -- Mailboxes --
    /// Subscribe to incoming messages for a local pid. The
    /// pid must have been allocated via local_pid() on this
    /// node; foreign pids return None. Uses the node-default
    /// overflow policy from `NodeConfig::mailbox_overflow_default`.
    pub fn subscribe(&mut self, pid: Pid) -> Option<Mailbox>;

    /// Subscribe with an explicit overflow policy.
    pub fn subscribe_with_policy(
        &mut self,
        pid: Pid,
        policy: MailboxOverflowPolicy,
    ) -> Option<Mailbox>;

    // -- Sending --
    pub fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError>;

    // -- Links + monitors --
    pub fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError>;
    pub fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError>;
    pub fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Reference, NodeError>;
    pub fn demonitor(&mut self, from: Pid, ref_: Reference) -> Result<(), NodeError>;

    // -- Exit signal --
    /// Send an exit signal to a (local or remote) pid. If the
    /// target is a local pid, the linked Mailbox observes an
    /// Exit event.
    pub fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError>;

    // -- Drive loop --
    /// Accept new inbound connections, dispatch inbound
    /// messages, tick outbound connections, run pool
    /// reconnect logic, process net_kernel / global protocol
    /// traffic.
    pub fn poll(&mut self, timeout: Duration) -> Vec<NodeEvent>;

    // -- Outbound peer management --
    /// Connect to a peer node. Returns the outbound
    /// DistConnection handle usable for direct dist
    /// operations (RPC, message send).
    pub fn connect(
        &mut self,
        peer: &NodeName,
    ) -> Result<&mut rizer_erldist_blocking::DistConnection, NodeError>;

    pub fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError>;

    /// All peers, both accepted-inbound and dialed-outbound.
    pub fn peers(&self) -> Vec<NodeName>;

    // -- Shutdown --
    pub fn shutdown(self) -> Result<(), NodeError>;
}

pub enum SendTarget {
    LocalPid(Pid),
    RemotePid(Pid),
    LocalName(Atom),
    RemoteName { node: NodeName, name: Atom },
}

pub enum LinkTarget {
    LocalPid(Pid),
    RemotePid(Pid),
}

pub use rizer_symbols::MonitorTarget;

pub struct Mailbox { /* opaque */ }

impl Mailbox {
    /// Wait for a message up to timeout. Returns
    /// `Err(MailboxError::Killed { .. })` if the subscription
    /// was terminated by a `KillSubscription` policy.
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<MailboxEvent>, MailboxError>;
    /// Non-blocking check. Returns
    /// `Err(MailboxError::Killed { .. })` if the subscription
    /// was terminated by a `KillSubscription` policy.
    pub fn try_recv(&mut self) -> Result<Option<MailboxEvent>, MailboxError>;
    /// Number of pending messages currently queued.
    pub fn len(&self) -> usize;
}

pub enum MailboxError {
    /// The subscription was terminated by a `KillSubscription`
    /// overflow policy. The `reason` matches the atom or term
    /// configured on the policy and was used for the EXIT /
    /// DOWN signals delivered to linked / monitoring peers.
    Killed { reason: Term },
}

pub enum MailboxEvent {
    Message(Term),
    Exit { from: Pid, reason: Term },              // link broken
    MonitorDown { ref_: Reference, target: Term, reason: Term },
    NodeUp(NodeName),                              // if subscribed
    NodeDown { node: NodeName, reason: NodeDownReason },
}

pub enum NodeEvent {
    PeerConnected { node: NodeName, direction: PeerDirection },
    PeerDisconnected { node: NodeName, reason: NodeDownReason },
    InboundHandshakeFailed { peer: Option<NodeName>, error: String },
    SpawnRequest { from: Pid, ref_: Reference, mfa: SpawnMfa, opts: SpawnOpts },
    NetKernelQuery { from: NodeName, query: NetKernelQueryKind },
    GlobalProtocol { phase: GlobalPhase, from: NodeName },
    /// A `Backpressure` policy crossed its `high_water` and
    /// rizer-node stopped reading from the named peer's
    /// connection. The peer-side dist port will fill and
    /// report `busy_dist_port`.
    MailboxBackpressureEngaged { peer: NodeName, high_water_mailbox: Pid },
    /// The same connection drained below `low_water` and
    /// reads resumed.
    MailboxBackpressureReleased { peer: NodeName },
    /// A `KillSubscription` policy fired: the subscription for
    /// `pid` was terminated and the configured `reason` was
    /// delivered as EXIT / DOWN to linked / monitoring peers.
    SubscriptionKilled { pid: Pid, reason: Term },
}

pub enum PeerDirection { Inbound, Outbound }

pub enum NodeDownReason {
    Closed,
    PeerNotResponding,
    TickTimeout,
    Error(String),
}

pub struct SpawnMfa {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
}

pub struct SpawnOpts {
    pub link: bool,
    pub monitor: bool,
    pub group_leader: Option<Pid>,
    pub other: Vec<Term>,                          // unknown opts pass-through
}

pub trait SpawnHandler: Send + Sync {
    fn handle(&self, request: SpawnRequest) -> SpawnResponse;
}

pub struct SpawnRequest {
    pub from: Pid,
    pub ref_: Reference,
    pub mfa: SpawnMfa,
    pub args: Vec<Term>,
    pub opts: SpawnOpts,
}

pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned. Reply
    /// SPAWN_REPLY with the pid plus appropriate flags.
    Accepted { pid: Pid },
    /// Refused: reply with this error reason atom.
    Refused { reason: Atom },
}

pub trait GlobalHandler: Send + Sync {
    fn handle(&self, phase: GlobalPhase, from: &NodeName) -> GlobalResponse;
}

pub enum GlobalPhase {
    InitConnect { version_tag: Term },
    LockIsSet { lock_id: Term, my_tag: Term },
    Exchange { name_list: Vec<Term>, name_ext_list: Vec<Term>, my_tag: Term },
    Resolved {
        his_resolved: Term,
        his_known: Term,
        names_ext: Vec<Term>,
        my_tag: Term,
    },
    InSync { is_known: bool },
}

pub enum GlobalResponse {
    /// Send an in_sync cast back claiming zero names. The
    /// default response from HonestStub.
    InSync,
    /// Drop the message silently.
    Drop,
    /// Disconnect: this exchange is unrecoverable.
    Disconnect,
}

pub enum NetKernelQueryKind {
    Nodes,
    MonitorNodes { enabled: bool, options: Term },
    GetStatus,
    Other(Term),
}

pub enum NodeError {
    BindFailed { addr: SocketAddr, source: io::Error },
    EpmdRegistrationFailed { source: rizer_epmd_blocking::EpmdBlockingError },
    InvalidConfig { reason: String },              // creation == 0, etc.
    UnknownPid { pid: Pid },
    PidNotLocal { pid: Pid },
    NameAlreadyRegistered { name: Atom, current: Pid },
    NameNotRegistered { name: Atom },
    PeerNotConnected { node: NodeName },
    ConnectFailed { node: NodeName, source: String },
    DispatchFailed { reason: String },
    HandshakeFailed { source: String },
    Shutdown,
}

// -- TLS server config (re-export from the TLS adapter) --
pub use rizer_erldist_tls_blocking::TlsServerConfig;
```

### Internal subsystems

The scope doc declares which subsystems exist; their internals
are implementation detail and may shift inside v0.1's
single-commit buildout. The seven subsystems are:

1. **Process registry.** Allocates monotonic local pids and
   references. Pid allocation is the `(id, serial)` pair OTP
   uses: `id` increments per call up to a per-version max, and
   `serial` increments when `id` wraps. Reference allocation is
   a thread-local-style monotonic counter producing
   three-`Uint32`-word references via
   `rizer_symbols::Ref::new(node, creation, &[u32; 3])`. Both
   live under the `Node` mutably; allocations are O(1).

2. **Mailbox manager.** Per-pid `VecDeque<MailboxEvent>` plus a
   wakeup signal. `Node::subscribe(pid)` hands the consumer a
   `Mailbox` that drains its slot. Unbounded by default --
   matches OTP's mailbox semantics
   (`erts/emulator/beam/erl_message.c::queue_messages` performs
   no bounds check on enqueue; only an exiting receiver drops).
   Pressure propagates to the sender via TCP receive-window
   backpressure -- once our kernel buffer saturates, the peer's
   dist port queue crosses `erts_dist_buf_busy_limit` per
   `dist.c:3650-3653` and reports `busy_dist_port`, which
   suspends the peer-side sender. Consumer-configurable policy
   via `MailboxOverflowPolicy`: `Unbounded` (default),
   `Backpressure` (TCP-level pause achieved by not reading from
   the socket; equivalent in effect to the peer entering
   `busy_dist_port`), `KillSubscription` (analogous to OTP's
   `process_flag(max_heap_size, #{kill => true})` per
   `erts/preloaded/src/erlang.erl:8131-8141` -- fires EXIT /
   DOWN signals and dead-letters the subscription).

3. **Peer registry.** `HashMap<NodeName, PeerEntry>` tracking
   both inbound (accepted) and outbound (pool-managed)
   connections. `PeerEntry` carries the `NodeName`, the
   `PeerDirection`, the `DistConnection` handle (or
   pool-slot reference), the negotiated `creation`, and the
   negotiated `DFlags`. The pool and the inbound map share the
   same registry surface to the rest of the node; the
   distinction is internal bookkeeping.

4. **Net_kernel responder.** Matches inbound `REG_SEND`
   envelopes addressed to the atom `net_kernel`. For each
   understood shape, emits a `NodeEvent::NetKernelQuery` and
   either responds (Participate) or no-ops (Minimal). The peer
   side's `dist_ctrlr` registration is **intra-node on the
   peer** -- the rizer-node never sees that envelope on the
   wire (verified against `net_kernel.erl`'s
   `handle_info({dist_ctrlr, ...}, ...)` clause). Likewise the
   peer's `monitor_nodes` bookkeeping moved into the emulator
   (`net_kernel.erl:468-481`); rizer-node does not implement
   the inbound `monitor_nodes` handler because peers do not
   send those messages to remote nodes. What the responder
   **does** answer:
   - `nodes()`-equivalent queries explicitly cast at us by
     peer tooling -- a peer's RPC into our `net_kernel` asking
     about our view of the cluster. Participate returns our
     peer registry; Minimal returns the empty list.
   - `get_status` and friends if a peer requests them.
   Most net_kernel traffic in healthy operation is intra-peer;
   the responder's job is to not look broken when a peer's
   diagnostic tools probe us directly.

5. **Global responder.** Matches inbound `REG_SEND` envelopes
   addressed to the atom `global_name_server`. The wire shape
   is `{'$gen_cast', Tuple}` (the standard `gen_server:cast`
   envelope); the responder strips the `'$gen_cast'` wrapper
   and matches `Tuple` against the externally-initiated cast
   clauses in `global.erl:1163-1308+`. The five "phases"
   exposed in `GlobalPhase` are the externally-driven
   steady-state surface (`init_connect`, `lock_is_set`,
   `exchange`, `resolved`, `in_sync`); the additional cast
   clauses (`new_nodes`, `async_del_name`, `async_del_lock`,
   `lock_set`) are dropped silently by both `HonestStub` and
   `Refuse` -- our "zero names, no consensus" stance means
   we have nothing useful to say about them. The dropped
   clauses are not enumerated in `GlobalPhase` because
   surfacing every variant would expand the public API
   without giving consumers anything actionable; if a use
   case for observing them surfaces, the right move is to
   add a `GlobalPhase::Other(Term)` variant rather than
   enumerate the full set.

   Dispatch per `GlobalStrategy`:
   - `HonestStub` responds `InSync` to `InitConnect`
     (immediately casting `{in_sync, OurNode, true}` back to
     `global_name_server` on the peer, which removes us from
     the peer's `{pending, OurNode}` map per
     `global.erl:1302`), drops the other phases silently.
     The init_connect_ack roundtrip introduced at
     `?verify_connect_vsn` is short-circuited by the
     immediate in_sync; peers that gate strictly on the ack
     are a deferred design question (Open question 11).
   - `Refuse` drops every phase. The peer's
     `global_name_server` keeps us in `{pending, OurNode}`
     until cancellation; some peer-side logging may surface.
   - `Custom` delegates each phase to the consumer-supplied
     `GlobalHandler::handle` and acts on the returned
     `GlobalResponse`.

6. **SPAWN_REQUEST handler.** When inbound bytes are decoded
   into a `SPAWN_REQUEST` / `SPAWN_REQUEST_TT` envelope per
   `dist.c:2884-3009`, the decoder enforces the same wire-shape
   validation OTP enforces (lines 2912-2928):
   - `Ref` external-ref check;
   - `From` external-pid check;
   - `GL` pid check (local **or** external pid accepted);
   - `MFA` 3-tuple with atom / atom / small-int.
   Validation failure surfaces as `DecodeError::InvalidSpawnRequest`
   and tears down the dist connection (OTP does the same via
   `goto invalid_message`). On a valid request the registered
   `SpawnHandler` is called with the parsed `SpawnRequest`;
   its `SpawnResponse` drives the corresponding
   `SPAWN_REPLY` / `SPAWN_REPLY_TT` reply. The reply tuple
   carries a `flags` field; the flag bits
   (`dist.h:185-186`) are `LINK = 1`, `MONITOR = 2`. On
   `Accepted`, the flags are derived from the request's
   `SpawnOpts { link, monitor }`. On `Refused { reason }`,
   the flags field is `0` (OTP sends `make_small(0)` at
   `dist.c:2974`). With no handler installed, every request is
   refused with the atom `noproc`. Handler calls are synchronous
   from the poll loop's thread -- see Open question 4 on
   long-running handlers.

7. **Acceptor loop.** Each `poll` call drains any pending TCP
   accepts from the listener, drives the inbound handshake (per
   `dist_util.erl:202-241`) through `rizer-erldist-blocking`'s
   acceptor flow, registers the resulting connection in the
   peer registry, and emits the matching `PeerConnected`
   `NodeEvent`. Handshake failures (bad cookie, version mismatch,
   missing mandatory flag) surface as
   `InboundHandshakeFailed` with the typed error stringified
   into the diagnostic; the inbound socket is closed without
   adding to the registry.

### `poll`

A single call sequences:

1. Drain pending TCP accepts and drive their handshakes.
2. Drive every `Up` outbound adapter's `poll` for a slice
   (per `rizer-dist-pool::tick` semantics), translating
   adapter events into node-level dispatch (inbound message
   delivery to mailboxes, net_kernel / global responder
   dispatch, SPAWN_REQUEST handler dispatch).
3. Drive every accepted inbound adapter equivalently.
4. Run the pool's reconnect bookkeeping for outbound peers
   that have dropped.
5. Drain `pending_events` and return them.

`poll` returns as soon as one event is available *or* the
timeout elapses, whichever comes first, mirroring
`rizer-erldist-blocking::DistConnection::poll`'s contract.

### `connect`

Establishes an outbound dist connection to the named peer
through the internal `rizer-dist-pool`. The pool's connector
closure is wired internally by `Node::start` against the node's
own cookie / handshake identity / TLS config; consumers do not
build it. On success the call returns a mutable borrow of the
`DistConnection`; consumers wire RPC envelopes through it the
same way they would with `rizer-erldist-blocking::connect`
directly. The pool's reconnect logic continues to apply: if the
returned connection later drops, the next `connect(peer)` call
triggers a reconnect attempt.

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Async runtimes.** ADR 0002. A `rizer-node-tokio` sibling
  earns its place if and when a consumer surfaces with a
  workload that the blocking shape cannot serve. This crate
  stays std-only.
- **Salsa.** ADR 0003. The node is operational, not a query
  cache.
- **Logging.** Foundation rule. The node emits typed
  `NodeEvent`s and typed errors; consumers decide whether to
  log them.
- **Real global name registration.** `GlobalStrategy::HonestStub`
  claims zero names and never serves any; full participation
  in the global consensus protocol (lock acquisition, name
  resolution, conflict resolution per `global.erl`'s 1.2k-line
  state machine) is a substantially different abstraction. If a
  consumer surfaces who needs full global participation, a
  `rizer-node-global-full` sibling crate covers it; it does not
  retrofit into this crate.
- **Cluster orchestration.** Fanning queries across peers is
  `rizer-cluster-fanout`'s job; rolling out releases is
  `rizer-rollout`'s. The node is the substrate, not the
  orchestrator.
- **Authoring application-level processes that look real.**
  This crate is a *node*, not an application framework. There
  is no `gen_server`-shaped helper, no `supervisor`-shaped
  helper, no `application` lifecycle. The consumer wires their
  own logic against the `Mailbox` / `SpawnHandler` /
  `GlobalHandler` hooks; whether that logic looks like a
  gen_server, an actor system, or a flat dispatcher is the
  consumer's choice.
- **DoS hardening against malicious peers.** Inherits the
  protocol-tier trust model: cookie-authenticated peers are
  trusted to follow the protocol. We bound frame sizes via the
  state machine's caps; we do not harden against attacker-tuned
  dist impersonators.
- **Process priority semantics.** OTP processes carry a
  `priority` (low / normal / high / max) honoured by the
  emulator's scheduler. rizer-node's `Mailbox` is a flat
  FIFO with bounded depth; it has no scheduler, no
  priority. A consumer that needs prioritised dispatch
  picks the order in which it drains different mailboxes
  itself. Out-of-domain because we are not the BEAM
  scheduler.
- **`trap_exit`-style mailbox semantics.** OTP processes
  flagged `trap_exit` receive `{'EXIT', From, Reason}`
  messages instead of being killed when a link breaks.
  rizer-node already delivers
  `MailboxEvent::Exit { from, reason }` for every linked
  exit (we cannot kill a Rust-side mailbox the way the BEAM
  kills a process), so the `trap_exit` toggle has no
  analogue. The consumer ignores the variant if they did
  not link.
- **Application controller participation.** OTP's
  `application_controller` handles `application:start/1`,
  config queries, and cluster-wide application lifecycle.
  A Mode C rizer-node could in principle answer
  `application_controller`-flavoured probes; we do not.
  Out-of-domain because rizer-node is a node substrate, not
  an application framework -- the consumer wires their own
  surface for these queries if needed.
- **Code-load instruction handling.** A peer can attempt
  `code:load_module/1` via RPC against our node. rizer-node
  has no code path to load into; the RPC fails naturally
  (no `code` module on our side). Out-of-domain because we
  do not host Erlang bytecode; the companion library
  (`rizer_companion`) is the correct surface for any
  code-load coordination on the peer side.
- **Tracer destination role.** A peer could call
  `erlang:trace/3` with a rizer-node-side pid as tracer.
  Trace messages would arrive as ordinary sends to the
  mailbox; we deliver them transparently. Acting as a
  *richer* tracer (with `trace_pattern`, match-spec
  evaluation, etc.) is out-of-domain because we are not
  a BEAM trace consumer; `rizer-trace-live` is the home
  for trace-event consumption.

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **Full `global` participation.** *Tool-builder test:* a
  tool that wants its registered names to be globally
  resolvable, or that wants to participate in the
  global-name resolution dance, would expect this.
  *Engineering reason:* implementing the consensus protocol
  requires committed real-OTP captures of the five phases
  under both healthy and conflict-resolution conditions,
  plus careful conformance against the
  `~/github/erlang/otp/lib/kernel/src/global.erl` state
  machine. `HonestStub` is the right primitive at this
  layer; full participation is a separate substantial
  undertaking that lands as a sibling crate when a
  consumer's use case justifies the work.
- **`pg` (process groups) participation.** *Tool-builder
  test:* a tool that wants to join a process group across
  the cluster. *Engineering reason:* `pg` is its own
  protocol with its own state machine, distinct from
  `global`. Lands as a sibling crate (`rizer-node-pg`) when
  a consumer surfaces.
- **Outbound `monitor_nodes` subscription.** *Tool-builder
  test:* a tool that wants to *receive* `nodeup` / `nodedown`
  notifications from peers about *their* cluster view.
  *Engineering reason:* in OTP this is a process-flag
  feature inside the emulator (`net_kernel.erl:468-481`
  delegates to `process_flag(monitor_nodes, _)`); from
  *outside* the BEAM the equivalent is an RPC into a small
  observer process on the peer that subscribes locally and
  forwards events to us. The companion library is the
  natural deployment site (see Open question 13).
  Complementary to inbound delivery; lands when a tool
  surfaces that needs the cluster-wide view from a peer's
  perspective.
- **Dynamic node names (`DFLAG_NAME_ME`).** *Tool-builder
  test:* a short-lived rizer-node that wants the peer to
  assign its name (the way ephemeral observer nodes do).
  *Engineering reason:* dynamic names require an
  `unnamed@host`-style identity until the peer's handshake
  assigns a name, and the resulting name must be threaded
  through outbound encoding (every `Pid` / `Ref` we emit
  carries the assigned name once assigned). The
  request-side flag is at `dist_util.erl:148-149` and the
  reply lives in `dist_util.erl`'s `recv_status_reply`
  path. Adds non-trivial state-machine complexity to the
  acceptor without an articulated workload at v0.1.
- **`DOP_ALIAS_SEND` / `DOP_ALTACT_SIG_SEND`.** *Tool-builder
  test:* a peer using `erlang:alias/1` and addressing us via
  the resulting alias, or using the OTP 27+ alternative-
  action signal API. *Engineering reason:* aliases require a
  parallel registry alongside the per-pid mailboxes, and
  the alias-creation BIF is peer-side -- a rizer-side process
  cannot create an alias for itself today since we have no
  BIF analogue. Receiver-side decoding is straightforward;
  the deferral is for emitting alias sends and creating
  aliases ourselves, both of which need a richer process
  model than v0.1's mailbox-on-a-local-pid surface.
- **Payload-vs-control exit framing.** v0.1 emits the
  payload exit variants (`DOP_PAYLOAD_EXIT` /
  `DOP_PAYLOAD_EXIT2`) when `DFLAG_EXIT_PAYLOAD` was
  negotiated and accepts both payload and legacy forms
  inbound. Toggling between the two for legacy-OTP
  compatibility is not exercised at v0.1 because the
  peer-OTP floor is 26.0; the negotiation is on by default
  for the supported range.
- **Per-pid fairness in `Backpressure` mode.** v0.1 pauses
  reads at the connection level, which affects every pid
  whose messages share that TCP socket with the high-water
  pid. *Engineering reason:* per-pid isolation would require
  either a separate TCP connection per local pid (peers do
  not multiplex like this) or an in-process priority router
  that reorders the inbound stream by destination, neither
  of which fits the v0.1 surface. The whole-connection
  pause is the OTP-faithful primitive (it is what would
  happen if our entire BEAM process slowed down).
- **Per-mailbox heap accounting.** `KillSubscription`'s
  `max` is a message-count limit. OTP's `max_heap_size`
  tracks heap usage in words, including the serialized
  payload of each queued message. *Engineering reason:*
  matching the heap-size semantic requires walking each
  enqueued message to compute its serialized size and
  maintaining a running total per mailbox. Message-count
  bounds are the simpler primitive that catches the
  same misbehaviour shape (peer floods one pid). Trigger:
  a consumer surfaces a workload where a few large
  messages should trip the limit ahead of many small ones.

## Definition of done for v0.1

- The full public surface implemented per the *Public surface*
  section. No `unsafe`, no `panic!` on user input, no `unwrap`
  in non-test code.
- `Node::start` binds the listener, registers the node with
  EPMD via `rizer-epmd-blocking`, and begins accepting inbound
  connections.
- Mode B and Mode C both functional:
  - Mode B advertises `DFLAG_PUBLISHED = 0`; handshake
    completes with real OTP peers; `nodes()` on a Mode B peer
    does *not* include us.
  - Mode C advertises `DFLAG_PUBLISHED = 1`; handshake
    completes; `nodes()` on a Mode C peer *does* include us;
    the peer's own `net_kernel` registers its view of our
    dist controller cleanly (intra-peer; no wire envelope).
- `SpawnHandler` callback fires on inbound `SPAWN_REQUEST` and
  `SPAWN_REQUEST_TT`; the matching `SPAWN_REPLY` /
  `SPAWN_REPLY_TT` is sent based on the handler's response.
  No handler => uniformly refused with `noproc`.
- `GlobalStrategy::HonestStub`: the `init_connect` ->
  `in_sync` flow works; the peer's `global_name_server` does
  not log errors over the connection lifetime.
- `Mailbox` subscription delivers inbound messages from real
  OTP peers to the registered local pid.
- `MailboxOverflowPolicy` exercised end-to-end:
  - `Unbounded`: peer sends 100k messages to a subscribed
    local pid; all delivered. Memory pressure noted but
    tolerated.
  - `Backpressure { high_water, low_water }`: peer floods our
    mailbox; once `high_water` is crossed, rizer-node stops
    reading from the peer's TCP socket;
    `MailboxBackpressureEngaged` fires; the peer's dist port
    is observed in the `busy_dist_port` state (peer-side
    `erlang:system_info(dist_buf_busy_limit)` correlation);
    the subscribing consumer observes "no new messages"
    without crash. Drain the mailbox; once below `low_water`
    reads resume; `MailboxBackpressureReleased` fires.
  - `KillSubscription { max, reason }`: peer floods our
    mailbox past `max`; the subscription dies; a linked
    peer pid receives the EXIT signal with `reason`; a
    monitoring peer pid receives the DOWN signal with
    `reason`; `SubscriptionKilled` fires on the local
    `NodeEvent` stream; subsequent `Mailbox::try_recv`
    returns `Err(MailboxError::Killed { reason })`.
- `link` / `monitor` / `exit` flows work between local and
  remote pids. The matching `Mailbox` events (`Exit`,
  `MonitorDown`) fire.
- Real-OTP integration test at
  `crates/rizer-node/tests/realotp.rs`, `#[ignore]`-gated.
  Spins up an `OtpFixture` node, starts a `rizer-node` in Mode
  C, connects, verifies `nodes()` on the fixture returns the
  rizer node, registers a name, sends a message back and
  forth, verifies the mailbox receives it, kills the fixture,
  verifies the mailbox observes `NodeDown`.
- Mode B equivalent test: verifies `nodes()` on the peer does
  *not* include the rizer node when in Mode B; messaging via
  `RegSend` from the peer to our registered name still works.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green: `cargo build --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Per-`NodeError` variant unit test asserting the specific
  typed error fires for the constructed scenario.
- Scope-doc Status set to `ready (v0.1)` and the per-crate
  at-a-glance row in `02-roadmap.md` updated accordingly.

## Trust model

Per-crate-tier. The node trusts cookie-authenticated peers for
their protocol claims about identity and framing, the same
posture as `rizer-erldist-blocking` one layer down. The
acceptor checks the cookie on every inbound handshake; bad
cookies surface as `InboundHandshakeFailed` and close the
inbound socket without a registry entry.

The `SpawnHandler` is consumer-supplied. The consumer decides
what to do with foreign code requests -- accept and run the
MFA, accept and synthesise a placeholder pid, refuse with any
atom reason. This crate validates the wire shape and dispatches
the parsed `SpawnRequest`; what to do with it is policy, not
mechanism. A consumer that wires a permissive
`SpawnHandler::Accepted` into a node exposed on a hostile
network is doing something the trust model does not vouch for;
the same applies to peer-supplied messages and the
consumer-supplied `Mailbox` consumer.

Same-access caveat: the user attacking themselves (registering
hostile peers, wiring a malicious `SpawnHandler`,
manufacturing a malformed `NodeConfig`) is out of scope.

## Performance budget

- **Workload.** Tens of peers + thousands of messages per
  second is the steady-state cap at v0.1.
  Tool-builder profile: a forensic probe, a cluster
  controller, or a language server holding a handful of
  inbound connections from BEAM peers. Not a high-throughput
  message bus.
- **Cold path.** `Node::start` is one-per-process. Budget is
  dominated by the EPMD registration round trip plus the TCP
  bind. Sub-second on a healthy host.
- **Warm path.** Per-message dispatch microseconds; per-tick
  microseconds. Mailbox push is O(1) under the bounded queue.
  Per-peer poll cost is `rizer-erldist-blocking::poll`'s cost
  plus the pool's bookkeeping.
- **"Don't be embarrassing."** The node is not in any hot
  loop today.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a consumer workload where the
  message-dispatch latency or peer-fan-in capacity becomes
  visible (a forensic agent monitoring many BEAM nodes; a
  cluster-controller multiplexing thousands of inbound
  events per second).

## Runtime stance

Blocking adapter, `!Send` (owns `TcpListener`, the pool, and
per-peer adapter state). `!Sync` (concurrent `send` / `poll`
from two threads would race on the internal registry and
mailbox state). Single-threaded drive via `poll`. Matches the
rest of the blocking foundation.

Consumers wanting threaded multi-mailbox dispatch wrap the
`Node` behind their own threading model -- a typical shape is
one thread owning the `Node` and driving `poll`, and per-pid
worker threads holding `Mailbox` handles that the owner thread
hands them at `subscribe` time. The `Mailbox` itself is `Send`
(the underlying queue uses a `Mutex` internally so the
draining side can run on a different thread from the side that
fills it during `poll`).

The node spawns no threads internally. No async, no `tokio` /
`async-std` / `mio`. No salsa. No logging.

## Test strategy

- **Unit tests.** `NodeConfig` validation (creation == 0 ->
  `InvalidConfig`); identity allocation (monotonic Pid +
  Reference); peer registry add / remove; named-process map
  insert / collision / unregister / whereis; mailbox enqueue /
  drain under each `MailboxOverflowPolicy` variant.
- **Mock-driven tests.** Net_kernel responder dispatches each
  understood request shape; global stub returns `in_sync` on
  `init_connect`; the consumer-supplied `SpawnHandler` is
  invoked with the parsed `SpawnRequest` for both
  `SPAWN_REQUEST` and `SPAWN_REQUEST_TT` envelopes. Mocks use
  `rizer_otp_harness::mock::MockAdapter` per the shared
  test-mock pattern.
- **Real-OTP integration tests (`#[ignore]`).** Full
  handshake in both directions (inbound + outbound); Mode B
  vs Mode C visibility against an `OtpFixture`;
  `SPAWN_REQUEST` round trip from peer to node;
  `global` `init_connect` handshake completes without the
  peer logging errors; link semantics across nodes (link
  established, peer dies, our mailbox observes
  `MailboxEvent::Exit`); monitor across nodes (monitor
  established, peer-pid dies, our mailbox observes
  `MailboxEvent::MonitorDown`).
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracles live one layer down in
  `rizer-erldist`. The integration tests are the live
  differential for this crate's lifecycle and dispatch
  contracts.

## Open questions

These are deferred design decisions, each with a concrete
trigger for revisiting.

1. **Full global participation.** Deferred. Trigger: a
   consumer surfaces who needs globally resolvable names or
   participation in cross-cluster name resolution. The sibling
   crate is `rizer-node-global-full`; not earned at v0.1.
2. **Push subscription for `NodeEvent` stream.** Today
   `NodeEvent`s drain through `poll`; a consumer that wants a
   callback-shaped or channel-shaped event source builds it
   on top. Trigger: a consumer surfaces a use case where the
   poll model is awkward (typical candidate: a long-running
   observability agent that wants events in a background
   thread).
3. **Multiple `Node` instances in one process.** Each `Node`
   owns its own `TcpListener`, so running multiple in one
   process works mechanically. EPMD registration uses the
   node name as the key, so the consumer would need distinct
   node names per `Node`. Not in v0.1's exercised shape;
   verify if a consumer surfaces.
4. **`SpawnHandler` concurrency semantics.** v0.1 calls the
   handler synchronously from `poll`'s thread; a long-running
   handler blocks the poll loop. A future `SpawnHandler`
   variant returning a future / channel / completion handle
   would let consumers offload to a worker pool. Trigger: a
   consumer surfaces a workload where the synchronous
   semantics serialise too aggressively.
5. **Exposing the dist controller pid.** Mode C peers expect
   a registered pid for the controller; we synthesise one
   internally and the consumer cannot see it. A future
   `Node::dist_controller_pid()` getter would help
   introspection. Earned when a consumer surfaces who needs
   to reason about the controller pid (typical candidate: a
   forensic probe correlating peer-side `process_info`
   against our identity).
6. **Simultaneous outbound + inbound connect to the same
   peer.** OTP's `mark_pending` resolves this via the
   `ok_simultaneous` semantics
   (`dist_util.erl:224-366`). v0.1 lets the second arrival
   displace the first; the integration test verifies the
   resulting shape matches what an OTP peer would tolerate.
   Trigger: a consumer surfaces a workload where the
   resolution rule matters (a fan-out connecting to many
   peers that may also be dialing us simultaneously).
7. **`MailboxConfig` per `subscribe`.** Resolved.
   `MailboxOverflowPolicy` plus `subscribe_with_policy`
   covers per-pid configurability; `NodeConfig::mailbox_overflow_default`
   covers the node-wide default.
8. **Overflow policy diagnostics.** Resolved.
   `MailboxBackpressureEngaged` / `MailboxBackpressureReleased`
   identify the affected peer and high-water pid;
   `SubscriptionKilled` identifies the killed pid and the
   reason. Per-peer drop counters were a side effect of the
   drop-oldest design; the corrected design does not drop
   silently, so drop-count diagnostics have no analogue.
9. **Creation collision on restart.** When a rizer-node
   starts with a fresh `creation` value, peers with stale
   references to a *previous* rizer-node at the same name
   may still hold pids / refs encoded with the prior
   creation. OTP nodes solve this by having EPMD assign a
   new `creation` on each `ALIVE2_REQ` registration; we
   accept EPMD's assignment verbatim and trust the operator
   not to manually pre-seed colliding values. The
   alternative -- detecting and refusing
   creation-matches-old-references on inbound messages --
   requires tracking historical creations the consumer
   never told us about. Trigger for revisiting: a consumer
   surfaces who restarts a rizer-node frequently enough
   that peer-side stale references become a measurable
   nuisance.
10. **Dynamic node names (`DFLAG_NAME_ME`).** Deferred. The
    peer asks for a dynamic name during the handshake; we
    do not. Trigger: a consumer surfaces who wants their
    rizer-node to be ephemeral with peer-assigned identity.
11. **Strict-init_connect_ack peers.** `HonestStub`
    short-circuits the global protocol by sending
    `in_sync` immediately, skipping the
    `init_connect_ack` echo. The OTP source treats the ack
    as informational -- the peer's `handle_info` clause
    only logs misalignment and restarts; it does not gate
    `in_sync` recognition on a prior ack. A strict peer
    implementation could still gate; if one surfaces,
    `HonestStub` grows an "echo the ack then send in_sync"
    variant.
12. **`DOP_ALIAS_SEND` receive path.** Deferred to the same
    trigger as alias creation (Deferred section); receive-
    side alone is straightforward but pointless without a
    way to advertise an alias to a peer.
13. **Companion-mediated outbound monitoring.** A consumer
    wanting *peer-side* `nodes()` / `monitor_nodes` views
    can deploy a small process via the companion library
    (Open question in `rizer_companion`'s scope doc 4):
    the peer-side process subscribes locally and forwards
    events to a rizer-node mailbox. v0.1 leaves this as a
    consumer composition rather than a built-in feature;
    the trigger is a consumer who would build the same
    composition more than once.

## Notes on design choices

Six load-bearing decisions, surfaced because the alternatives
are tempting:

- **Single crate covers Mode B + Mode C.** Configuration
  distinguishes them; the underlying machinery (listener,
  acceptor, peer registry, mailbox, process registry,
  net_kernel responder) is mostly shared. The
  `DFLAG_PUBLISHED` bit plus the `NetKernelStrategy` plus the
  `GlobalStrategy` are the three knobs that differ between
  modes, and they are orthogonal to the rest of the surface.
  Splitting into `rizer-node-hidden` and `rizer-node-visible`
  would create artificial seams and force consumers who want
  both modes (a fan-out tool that talks to some clusters as
  hidden and others as visible) to instantiate two different
  types. The configuration shape is the right cut here.
- **Single-crate lifecycle pattern (no codec / -live split).**
  Per ADR 0017, the split applies to phase-9.5 BIF-query
  wrappers where the codec is the value-add. This crate's
  value-add is the lifecycle contract -- the listener, the
  acceptor, the peer registry, the dispatch loop. Splitting
  into a `rizer-node` codec + `rizer-node-live` adapter would
  be ceremony: the codec would have nothing meaningful to do
  (the wire shapes are owned by `rizer-erldist` two layers
  down). Matches the `rizer-anchor`, `rizer-trace-live`,
  `rizer-msacc-live` lifecycle-crate shape.
- **`SpawnHandler` pluggable; default refuses with `noproc`.**
  Foreign code execution is the consumer's policy decision,
  not ours. A node that wants to be a real peer for a
  cooperating cluster wires a permissive handler; a node that
  wants to be visible but inert (a forensic probe, an
  observability agent that should not run peer-supplied code)
  installs no handler and gets uniform refusal. Both shapes
  are first-class.
- **`GlobalStrategy::HonestStub` default.** Claims zero names,
  the peer's `global_name_server` does not log errors over
  the connection lifetime, but we do not pretend to
  participate fully. `Refuse` is offered for Mode B's spirit
  (no protocol response, peer times out and treats us as a
  non-participant); `Custom` is offered for the rare consumer
  that wants to inject domain-specific behaviour. The default
  picks the option that *looks* most like a real-but-empty
  node from the peer's perspective.
- **Poll-driven, no internal threads.** Matches the rest of
  the blocking foundation. A thread-per-peer shape inside the
  node would force a threading choice on every consumer plus
  shutdown / panic-handling complexity that does not earn its
  keep at this layer. Consumers that want a thread wrap the
  poll loop themselves.
- **Mailbox pressure model is OTP-faithful.** Default
  `Unbounded` matches OTP's mailbox semantics
  (`erl_message.c::queue_messages` does no bounds check on
  enqueue); pressure propagates to the sender via TCP
  receive-window backpressure and the peer-side
  `busy_dist_port` mechanism (`dist.c:3650-3653`) -- the
  same way OTP processes handle pressure between nodes.
  Configurable `Backpressure` and `KillSubscription`
  policies cover the two production-relevant cases (capped
  memory with sender-suspension; bounded-process-death
  analogous to `process_flag(max_heap_size, #{kill =>
  true})` per `erlang.erl:8131-8141`). Silent drop-oldest
  was rejected: it breaks the dist contract (peers expect
  `!` to deliver, modulo process death), masks problems
  instead of propagating them, and has no OTP analog.
- **`LocalNodeIdentity` not introduced in `rizer-symbols`.**
  Existing `rizer_symbols::Pid::new` and
  `rizer_symbols::Ref::new` accept the fields we need
  (node, creation, ids). A separate "local identity" type
  would be ceremony, not separation of concerns. ADR 0004's
  consolidation discipline argues against forks of identity
  types; we follow the existing constructors.

## Notes on shape

The public API is designed against the OTP source as the
canonical reference. The lifecycle (bind, register, accept,
handshake, dispatch, drop) mirrors `dist_util.erl`'s
`do_setup` / `do_accept` plus the `con_loop` driver, lifted up
from a per-connection scope to a per-node scope. The `Mailbox`
shape is the consumer-side equivalent of an OTP process's
mailbox; the `Node::send` shape is the consumer-side equivalent
of the `Pid ! Message` send.

The `SpawnHandler` and `GlobalHandler` traits are this crate's
own choices; the `NodeMode`, `GlobalStrategy`, and
`NetKernelStrategy` enums are this crate's framing of the OTP
peer's expectations. The wire-format claims (the five global
phases, the SPAWN_REQUEST / SPAWN_REPLY opcode set, the
DFLAG_PUBLISHED bit) all come from the OTP sources verbatim.

The existing acceptor flow lives in `rizer-erldist-blocking`
(per the foundation buildout amendment to that crate); this
crate consumes it. The companion-library scope doc
(`docs/companion/rizer_companion.md`) is the sibling artifact
that some consumers will deploy onto the peers this node talks
to (for `rizer-anchor`-style cleanup-on-disconnect work);
`rizer-node` itself does not require it. Consumers wanting
peer-side coordination beyond what dist signals can express
(ETS introspection, peer-side `monitor_nodes` forwarding, the
broader hook surface listed in the companion's *Future
expansion* notes) can deploy the companion alongside the
rizer-node deployment; the integration is loose -- the
companion exposes a typed RPC surface and rizer-node makes
ordinary RPC calls through its outbound peer connections.

## Cross-doc reference: rizer_companion

The peer-side library at `docs/companion/rizer_companion.md`
is intentionally not a dependency: a rizer-node operating
without the companion is a complete, supported deployment
shape. The companion earns its place when the consumer wants
something the dist wire cannot express -- chiefly
cleanup-on-disconnect (the rizer-anchor flow) and peer-local
helpers (ETS iteration, future code-load coordination). Both
docs evolve independently within their own scope; the
boundary between them is the wire (dist messages,
cookie-authenticated, defined by the protocol crates).
