# erly-node-blocking

Status: ready
Release: v0.1
Layer: 7 (see xtask layer map)
Dependencies: `erly-symbols`, `erly-etf`, `erly-node-substrate` (the
`NodeSubstrate` seam, ADR 0034), `erly-erldist`, `erly-erldist-blocking`
(consumes the acceptor flow added by the foundation buildout amendment),
`erly-erldist-tls-blocking` (the TLS listener / outbound path, selected
when `NodeConfig::tls` / `tls_connect` is set), `erly-epmd-blocking`,
`erly-rpc` (node-bound RPC client construction via `Node::start_rpc`),
and the `erly-X-blocking` client families wired by the
`Node::start_X_blocking` constructors (ADR 0025). v0.1 does not depend
on `erly-dist-pool-blocking` or `erly-cookie`: outbound peers are driven
by a direct per-peer poll loop (no pool layer), and cookie validation
lives inside the `erly-erldist-blocking` handshake.
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default)

## What this crate is

The crate that lets a Rust process *participate* in a BEAM
cluster as a peer node rather than only initiating client
connections to it. A `Node` owns a TCP listener, an EPMD
registration, an outbound connection pool, a per-peer inbound
acceptor, a process registry, a mailbox manager, and the
protocol responders that BEAM peers expect any node to provide.
The caller drives the whole thing via `poll(timeout)`,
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
`erly-erldist-blocking::connect` directly and does not reach
for this crate. The line is "do you need to accept inbound dist
connections" -- if no, Mode A is the simpler answer.

This is a lifecycle-oriented crate per AGENTS.md's "live-node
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
  in OTP 26 -- both **must** be advertised by the erly node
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
  `net_kernel:publish_on_node/1`. The `DFLAG_NAME_ME` clause
  at line 148 is responder-side (caller substitutes the
  *peer's* `PreOtherFlags` here on inbound at `:212`);
  erly-node-blocking neither requests nor honours dynamic names (see
  Open question 10).
- Inbound handshake flow:
  `dist_util.erl:202` (`handshake_other_started`) calling
  `recv_name` (line 209), `send_status` (224 -- the
  `send_status` calls live inside `mark_pending`'s body at
  324, 331, 336, 341), `mark_pending` (function body at
  316-372, the accept-or-reject decision point),
  `send_challenge` (228), `recv_challenge_reply` (236),
  `send_challenge_ack` (241).
- `net_kernel` `{dist_ctrlr, Ctrlr, Node, SetupPid}` handler
  (peer registers the dist controller after setup):
  `~/github/erlang/otp/lib/kernel/src/net_kernel.erl` -- the
  `handle_info({dist_ctrlr, ...}, ...)` clause. This is an
  **intra-node** message inside the peer's own VM (peer-side
  setup-process notifies peer-side net_kernel); erly-node-blocking
  does not send or receive a `dist_ctrlr` envelope over the
  wire. The peer's `dist_ctrlr` registration happens entirely
  on the peer side once our handshake completes.
- `net_kernel` `{From, registered_send, To, Mess}` handler
  (`net_kernel.erl` `handle_info` clause): wire-level
  `REG_SEND` envelopes addressed to any registered atom on
  the peer flow through this clause when the receiver is
  net_kernel itself. The erly-node-blocking net_kernel responder
  participates by **answering REG_SEND envelopes addressed
  to the atom `net_kernel`** from peers (our local responder).
- `net_kernel` `{From, badcookie, To, Mess}` disconnection:
  `net_kernel.erl` `handle_info({_, badcookie, _, _}, ...)`
  clause near the registered_send handler. Sent inside the
  peer when its dist receives bad-cookie traffic from us; not
  a wire message erly-node-blocking emits.
- **`monitor_nodes` is emulator-side, not net_kernel-side.**
  `net_kernel.erl:468-481` documents that the feature moved
  into the emulator and is reached via the
  (intentionally-undocumented) `process_flag(monitor_nodes, _)`
  BIF. Subscriber state lives in the VM, not in
  `net_kernel`'s gen_server state. Net_kernel only emits the
  `nodeup` / `nodedown` notifications; the emulator handles
  subscription bookkeeping. Implication for erly-node-blocking: when
  *we* are the peer being monitored, no `monitor_nodes` cast
  reaches us over the wire -- the peer's emulator-side
  bookkeeping is private to that peer. The Mode C
  `Participate` strategy answers our own outbound
  `nodeup` / `nodedown` deliveries to local subscribers
  (callers using `Mailbox`); it does not implement the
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
  before considering us pending. **`HonestStub` now sends the
  ack** (extracting `HisTag` from `{Vsn, HisTag}` at
  `version_tag[1]`, generating a fresh `MyTag` ref) before
  the existing `{in_sync, OurNode, true}` cast; the peer
  treats us as synced without going through the lock /
  exchange / resolved dance. The init_connect_ack is
  implemented; the broader `global` consensus protocol (lock /
  exchange / resolved dance) remains deferred (see the
  *Full `global` participation* deferred entry).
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
  Error atoms emitted on reply (the canonical set OTP itself
  emits; erly-node-blocking's default + supported refuse atoms are
  chosen from this set, not invented):
  - `badopt` (`dist.c:2935`) when `erts_parse_spawn_opts`
    rejects the opts list.
  - `system_limit` (`dist.c:3003`) when `erl_create_process`
    fails with `SYSTEM_LIMIT` (process table full, etc.).
    This is the closest match for a node that *chooses* not
    to spawn -- we are saying "we hit a self-imposed limit."
    erly-node-blocking's convenience refuse atom
    (`SpawnResponse::refused_system_limit()`) is `system_limit` for
    this alignment.
  - `argument_list_decode_failure` (preloaded
    `erts_internal:dist_spawn_init/1` line 1065) when the
    argument list ETF decode fails on the spawned process
    side. This is the OTP-side analog of "we decoded the
    envelope but could not decode the embedded args." Not a
    erly-node-blocking default; surfaced as a typed decode error one
    layer down.
  erly-node-blocking does **not** emit `noproc`; `noproc` is the
  `gen_server:call`-against-a-dead-pid atom, not a
  SPAWN_REPLY refuse atom. The caller chooses the refuse
  atom via `SpawnResponse::Refused { reason }` (passed to
  `Node::reply_spawn_request`); the
  recommended atoms are the three OTP-canonical ones above
  plus the catch-all `unsupported` for "this node does not
  host that function family." Most peer RPC layers handle
  `{badrpc, _}` flexibly; a non-canonical atom surfaces
  there.
  Validation failures that hit `invalid_message` (lines 2892,
  2913-2928, 3005) **tear down the dist connection** rather
  than reply -- the peer interprets the close as a protocol
  fault. erly-node-blocking's SPAWN_REQUEST decoder treats wire-shape
  validation failures the same way: return
  `DecodeError::InvalidSpawnRequest` and surface a
  `PeerDisconnected { reason: Error(_) }` event.
  `SPAWN_REPLY` flags
  (`~/github/erlang/otp/erts/emulator/beam/dist.h:185-186`):
  `LINK = 1 << 0`, `MONITOR = 1 << 1`. When the caller
  replies `SpawnResponse::Accepted`, the reply flags are derived
  from the request's `SpawnOpts { link, monitor }` -- the spawning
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
  `DFLAG_EXIT_PAYLOAD` is negotiated; erly-node-blocking accepts
  both forms inbound and emits the payload variants outbound
  when the negotiation succeeded. `DOP_ALIAS_SEND` is
  asymmetric: erly-node-blocking *emits* this opcode (to reply to a
  remote `'$gen_call'` whose tag is `[alias | Mref]`, via
  `SendTarget::AliasRef`) but does **not** decode it
  inbound (no analogue of `erlang:alias/0,1` exists on the
  Rust side). `DOP_ALIAS_SEND_TT` inherits the same
  asymmetry from erly-erldist: the codec carries the
  `trace_token: Option<Term>` field on `AliasSend` so a
  caller can emit `ALIAS_SEND_TT` outbound when a token
  is in flight; inbound `ALIAS_SEND_TT` is refused for the
  same reason as inbound `ALIAS_SEND` (no alias registry).
  `DOP_ALTACT_SIG_SEND` (op 37, OTP 28+) is handled for
  Pid-targeted and Name-targeted sub-cases (both send-style
  and exit-signal style); alias-targeted sub-cases remain
  deferred (no alias registry on the Rust side).
- Inbound `DOP_LINK` to a dead local pid: when the `to` pid
  has no subscribed mailbox (not alive), erly-node-blocking sends an
  immediate noproc EXIT back to the linking peer and records
  nothing in the link registry. Matches `dist.c:2244-2271`: when
  `erts_proc_sig_send_link` fails, OTP calls
  `erts_dsig_send_exit(&ctx, to, from, am_noproc)`. That helper
  is dflag-aware (`dist.c:1771-1784`), so the reply is
  `DOP_PAYLOAD_EXIT { from: to, to: from }` with `noproc` on the
  message payload when the peer negotiated `DFLAG_EXIT_PAYLOAD`,
  and `DOP_EXIT { from: to, to: from, reason: noproc }`
  otherwise.
  See also `docs/by-design.md` "Inbound Link to dead local pid".
- `monitor` on a target that does not exist: an immediate
  `noproc` DOWN to the caller, and nothing recorded. Both target
  shapes reach it -- a `MonitorTarget::Pid` naming a local pid
  this node has no trace of, and a `MonitorTarget::Name` that is
  not registered. OTP's `monitor/2` BIF (`bif.c`, the `monitor`
  static function) routes both through its `local_process:`
  label: it creates the monitor, tries to install it at the
  target with `erts_proc_sig_send_monitor`, and on failure calls
  `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target,
  am_noproc)`; the named form arrives there via
  `erts_whereis_name_to_id` returning `undefined`. OTP's
  origin-side entry is torn down when the caller processes the
  DOWN, so "record nothing" is the same observable end state.
  A watcher with no subscribed mailbox drops the DOWN -- it can
  observe nothing.

- `monitor` / `monitor_named` across a peer this node has not
  connected to: an immediate `noconnection` DOWN to the caller,
  and nothing recorded. Nothing here connects on demand, and
  `on_peer_disconnect` is the only thing that turns a recorded
  remote monitor into `noconnection` -- so a row recorded for a
  peer that never connected can never fire, and the caller waits
  on the ref forever. OTP answers on the spot: `monitor/2`'s
  `remote_process:` label runs `erts_dsig_prepare`, and on
  `ERTS_DSIG_PREP_NOT_ALIVE` / `ERTS_DSIG_PREP_NOT_CONNECTED`
  calls `erts_monitor_set_dead_dist` then
  `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target,
  am_noconnection)`. The `{Name, Node}` tuple form reaches the
  same label, so the named path is covered by the same clause.
  The DOWN object for the named form carries the *target* node,
  not this one.

  The liveness predicate for the pid case is `knows_local_pid`
  (mailbox subscription, link registry, or monitor registry),
  not the narrower `is_process_alive` (mailbox only). A
  host-spawned pid accepted for a `SPAWN_REQUEST` carries no
  mailbox but is a real process, and giving it a fabricated
  `noproc` would be worse than the stranded row this closes.
  What keeps such a pid visible is the accept-time bookkeeping
  in `send_spawn_reply`: the monitor when the request carried
  `monitor`, and the link when it carried `link`. OTP records
  the link on the spawning side too -- `erts_parse_spawn_opts`
  turns the option into `SPO_LINK`
  (`erl_process.c:12256-12259`) and `erl_create_process`'s
  `SPO_LINK` branch (`erl_process.c:13061-13069`) inserts a
  `ERTS_LNK_TYPE_DIST_PROC` link to the requester before the
  reply goes out with `ERTS_DIST_SPAWN_FLAG_LINK`
  (`erl_process.c:13100-13106`). A pid cannot die between the
  check and the record: `monitor` holds `&mut NodeCore` for its
  whole body, so no exit, peer event, or teardown can
  interleave.

  A pid carrying this node's name with a *different* creation
  -- one issued by a previous incarnation of this node -- takes
  the same immediate-`noproc` path. `is_local_pid` compares node
  atom AND creation, so such a pid is not local; without the
  special case it would fall to the remote branch, where our own
  name is never in the peer registry, no `MONITOR_P` goes out,
  and the recorded row could never fire. OTP reaches the same
  end state through a separate branch (`bif.c:802-816`: an
  external pid whose dist entry is `erts_this_dist_entry` gets
  `erts_proc_sig_send_monitor_down(..., am_noproc)` with no wire
  traffic). Note `is_process_alive` does *not* follow suit: it
  keeps the remote convention and reports such a pid alive,
  because liveness of a non-local pid is the owning node's
  business.

  Caller-visible consequence: a bare `Node::local_pid()` identity
  is not a process. Minting one and monitoring it without
  `subscribe`ing (or linking) it now yields `noproc` rather than
  a silent unfireable monitor. A host whose children are real
  node processes is unaffected; a host that hands out identities
  for entities the node does not manage has to say so by giving
  them a mailbox or a link.
- Pid / Reference wire format
  (`~/github/erlang/otp/erts/emulator/beam/external.h`):
  `NEW_PID_EXT = 'X' = 88`, `NEWER_REFERENCE_EXT = 'Z' = 90`,
  `V4_PORT_EXT = 'x' = 120`. The `creation` field is a u32
  on the wire under `DFLAG_V4_NC` (mandatory in OTP 26+).
  Per ADR 0012, erly-node-blocking accepts `creation = 0` only for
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
    erly-node-blocking emits; EPMD assigns a fresh creation on each
    `ALIVE2_REQ` registration, rolling through the range and
    wrapping.
  erly-node-blocking trusts EPMD's assigned creation: the EPMD reply
  carries the value, and erly-node-blocking uses it verbatim. If the
  caller pre-supplies `creation` in `NodeConfig` (e.g.,
  for test fixtures), it overrides EPMD's value.
- Pid / Reference construction is satisfied by the existing
  `erly_symbols::Pid::new(node, id, serial, creation)` and
  `erly_symbols::Ref::new(node, creation, &[u32])` (creation
  >= 4 for `BIG_CREATION`-era nodes; creation = 0 surfaces as a
  config error per ADR 0012).
- `killed` vs `kill` exit reason:
  `~/github/erlang/otp/erts/preloaded/src/erlang.erl::exit_signal/2`
  documents the transformation. When the runtime sends an
  untrappable `kill` exit signal (the shape produced by
  `process_flag(max_heap_size, #{kill => true})` per the
  `kill` clause in `process_flag/2`), linked processes
  observe the EXIT signal with reason `killed`, not `kill`.
  erly-node-blocking's `KillSubscription` policy targets that
  observed reason: the OTP-aligned default for `reason` is
  `atom("killed")`. Callers can override with a custom
  term; the default exists so the natural mapping is the
  zero-config one.
- `process_info(Pid, Item | ItemList)` key set + return
  semantics:
  `~/github/erlang/otp/erts/preloaded/src/erlang.erl` lines
  8348-8438 (the `process_info_item()` / `process_info_result_item()`
  type defs) and 8452-8471 (the documented per-key contract).
  Unknown pid -> `undefined` atom; known pid + unsupported
  key -> the key is **omitted** from the returned list
  (NOT `{Key, undefined}`); known pid + supported key ->
  `{Key, Value}` included. `registered_name` has a special-
  case: a process with no registered name returns
  `{registered_name, []}` in the list form (documented
  "strange behavior is because of historical reasons"),
  whereas the single-`Item` form returns bare `[]`.
- `sys` system message wire shape:
  `~/github/erlang/otp/lib/stdlib/src/sys.erl:748-758`. The
  module's API (`sys:get_state`, `sys:get_status`, `sys:resume`,
  `sys:suspend`, `sys:change_code`, `sys:terminate`,
  `sys:replace_state`, the debug shapes) all funnel through
  `send_system_msg/2,3`, which calls `gen:call(Name, system,
  Request)`. The `Label` argument to `gen:call` becomes the
  first tuple element on the wire: the receiver sees
  `{system, {FromPid, Tag}, Request}` (where `Tag = [alias
  | Mref]` for the remote path per `gen.erl:231-281`). The
  receiver is expected to either handle the message itself
  or delegate to `sys:handle_system_msg/6`, which never
  returns and dispatches to module callbacks
  (`system_continue/3`, `system_terminate/4`,
  `system_get_state/1`, etc., per `sys.erl:780-826`).
- `gen_server:call` / `gen:call` reply wire shape:
  `~/github/erlang/otp/lib/stdlib/src/gen.erl:240-282`
  (the local + remote `do_call` paths) and `gen.erl:547-553`
  (`reply/2`). Remote calls use a process-alias monitor: the
  caller does `erlang:monitor(process, Process,
  [{alias,demonitor}])`, builds `Tag = [alias | Mref]`, sends
  `{Label, {self(), Tag}, Request}` to the callee, and waits
  for `{[alias | Mref], Reply}`. The callee replies via
  `Pid ! {Tag, Reply}` -- the cons-cell shape on the wire is
  `[alias | Mref]`, addressed through the alias machinery so
  the reply remains routable even if the monitor has fired.
  erly-node-blocking's inbound RPC pattern (below) implements the
  callee side of this contract.

## Scope

A single `Node` handle, a `NodeConfig` for startup parameters, a
typed `NodeMode` / `GlobalStrategy` / `NetKernelStrategy` set
for behaviour selection, an event-driven inbound `SPAWN_REQUEST`
sub-protocol (`NodeEvent::SpawnRequest` + `Node::reply_spawn_request`,
ADR 0035) and pluggable `SystemMessageHandler` / `GlobalHandler`
traits for caller policy, a `Mailbox` for inbound-message
delivery to local pids, a `NodeEvent` stream for poll-driven
lifecycle reporting, and the typed errors. Everything the crate
does is reachable through that surface.

### Public surface

```text
pub struct Node {
    // owns:
    //   identity: NodeName + creation (cached on Node; authoritative copy on NodeCore)
    //   listener: NodeListener (plaintext or TLS, bound on configured addr)
    //   pending_outbounds: Arc<Mutex<HashSet<NodeName>>> (simultaneous-connect tiebreak)
    //   core: Rc<RefCell<NodeCore>>  (shared so Node-hosted client adapters can
    //                                 drive the same routing target as Node::poll)
    //
    // NodeCore owns:
    //   peer_registry: PeerRegistry  (single registry, both inbound and outbound)
    //   process_registry: ProcessRegistry
    //   named_processes: NamedProcessRegistry
    //   mailbox_manager: MailboxManager
    //   pending_events: VecDeque<NodeEvent>
    //   pending_spawn_requests: HashMap<Ref, SpawnRequestHandle>
    //     (node-internal stashed reply slots, keyed by request ref)
    //   link_registry / monitor_registry
    //   mode: NodeMode
    //   global_strategy: GlobalStrategy
    //   net_kernel_strategy: NetKernelStrategy
    //   system_message_handler: Option<Arc<dyn SystemMessageHandler>>
}

pub struct NodeConfig {
    pub name: NodeName,                            // e.g. "erly@host"
    pub cookie: String,                            // shared secret
    pub mode: NodeMode,
    pub bind: SocketAddr,                          // 0 = OS-assigned port
    pub epmd: erly_epmd_blocking::ConnectOptions,
    pub creation: u32,                             // > 0 (legacy 1-3 accepted; typical >= 4)
    pub global_strategy: GlobalStrategy,
    pub net_kernel_strategy: NetKernelStrategy,
    /// Pluggable handler for inbound `sys`-protocol system
    /// messages (`sys:get_state`, `sys:get_status`,
    /// `sys:suspend`, `sys:resume`, etc.). Default `None`:
    /// system messages are dropped silently and the peer's
    /// `sys:` call times out. Callers wanting their hosted
    /// processes to participate in the standard system-message
    /// protocol register a handler.
    pub system_message_handler: Option<Box<dyn SystemMessageHandler>>,
    /// Default policy used by `subscribe`. Defaults to
    /// `Unbounded` (OTP-faithful).
    pub mailbox_overflow_default: MailboxOverflowPolicy,
    /// Net tick time: inactivity period after which a peer is
    /// considered dead. Default 60 s (OTP `net_ticktime`).
    pub net_ticktime: Duration,
    /// Optional TLS accept config. When `Some`, the node binds a
    /// TLS listener and all inbound connections use TLS. OTP's
    /// `proto_dist` is node-wide and homogeneous; mixing TLS and
    /// plaintext peers is not supported.
    pub tls: Option<erly_erldist_tls_blocking::TlsAcceptOptions>,
    /// Optional TLS outbound connect config. When `Some`,
    /// `Node::connect` / `Node::connect_at_addr` use TLS. Set
    /// alongside `tls` for a TLS-distribution node (both sides use
    /// the same transport).
    pub tls_connect: Option<erly_erldist_tls_blocking::TlsConnectOptions>,
    /// Auto-refuse stale stashed `SPAWN_REQUEST`s after this
    /// duration. `None` (default): historic "hang the peer"
    /// behaviour; the requesting peer's timeout handles cleanup.
    /// `Some(d)`: each `poll` sweeps the stash and refuses any
    /// entry older than `d` via `SpawnResult::Error(system_limit)`.
    /// The sweep runs at most once per `d/4`. Set `d` shorter
    /// than the peer's own `?DIST_SPAWN_REQUEST_TIMEOUT` (~5 s
    /// in OTP) for a clean Refused reply before the peer gives up.
    pub spawn_defer_timeout: Option<Duration>,
}

pub enum MailboxOverflowPolicy {
    /// Default: unbounded mailbox. Matches OTP semantics
    /// (`erl_message.c::queue_messages` does no bounds check;
    /// only an exiting receiver drops). Memory pressure is the
    /// caller's problem; the peer will eventually feel TCP
    /// backpressure from us not reading fast enough (the
    /// `busy_dist_port` mechanism on the peer side handles
    /// propagation, gated by `erts_dist_buf_busy_limit` per
    /// `dist.c:3650`).
    Unbounded,

    /// Bounded with TCP-level backpressure. When any mailbox
    /// for the affected peer-connection reaches `high_water`
    /// messages, erly-node-blocking stops reading from the underlying
    /// TCP socket. The TCP receive window fills, the peer's
    /// dist port crosses `erts_dist_buf_busy_limit` and reports
    /// `busy_dist_port` (per `dist.c:3650-3653`), peer-side
    /// senders are suspended by the BEAM.
    ///
    /// Resume condition (multi-mailbox): reads resume only
    /// when **every** `Backpressure`-policy mailbox on the
    /// connection has drained below its own `low_water`. A
    /// single still-saturated mailbox keeps the connection
    /// paused. This preserves the no-message-lost guarantee
    /// and avoids the cycling failure mode where resuming on
    /// "any below low_water" repeatedly bounces the connection
    /// in and out of backpressure as the still-saturated
    /// mailbox keeps re-tripping `high_water`. See "Notes on
    /// design choices" for the rejected alternatives.
    ///
    /// Caveat: stopping reads affects the entire connection,
    /// not just one pid's mailbox. If peer X is flooding our
    /// pid A and we backpressure, peer X's messages to our pid
    /// B also stop arriving. A slow mailbox can therefore hold
    /// up faster ones sharing the same peer connection. Per-pid
    /// fairness would require message-priority routing not fit
    /// for v0.1 (covered by the "Per-pid fairness in
    /// `Backpressure` mode" deferred entry below).
    Backpressure { high_water: usize, low_water: usize },

    /// Bounded with subscription death. When the mailbox
    /// exceeds `max`, the subscription is terminated: linked
    /// peers receive EXIT signals with `reason`, monitors fire
    /// DOWN with `reason`. Analogous to OTP's `max_heap_size`
    /// mechanism with `kill = true` (per
    /// `erlang.erl:8131-8141` -- runtime sends an untrappable
    /// exit signal `kill` to the process when the limit is
    /// reached; the `kill` -> `killed` transformation per
    /// `exit_signal/2` means linked peers observe reason
    /// `killed`). The OTP-aligned default for `reason` is
    /// `atom("killed")`; callers wanting an unambiguous
    /// "erly-node-blocking killed this" reason supply a custom term.
    /// The `Mailbox` handle becomes dead-letter; future
    /// `try_recv` / `recv` calls return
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
    /// Caller-supplied handler (advanced; rare).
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

    /// Start a node without EPMD registration (Mode B test helper).
    /// Binds a listener and accepts inbound peers; no EPMD entry.
    pub fn start_no_epmd(config: NodeConfig) -> Result<Node, NodeError>;

    // -- Identity --
    pub fn name(&self) -> &NodeName;
    pub fn creation(&self) -> u32;
    pub fn listen_addr(&self) -> SocketAddr;

    // -- Identity allocation --
    pub fn local_pid(&mut self) -> Pid;
    pub fn local_ref(&mut self) -> Ref;

    // -- Locality checks --
    /// True if `pid` was minted by this node (node atom AND creation match).
    pub fn is_local_pid(&self, pid: &Pid) -> bool;
    /// erly analog of OTP `is_process_alive/1`. Local pid: true iff it
    /// has a subscribed mailbox. Remote pid: true by convention.
    pub fn is_process_alive(&self, pid: &Pid) -> bool;

    // -- Named processes --
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError>;
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError>;
    pub fn whereis(&self, name: &Atom) -> Option<Pid>;
    pub fn registered_names(&self) -> Vec<Atom>;

    // -- Mailboxes --
    /// Subscribe to incoming messages for a local pid. The
    /// pid must have been allocated via local_pid() on this
    /// node. Returns `Err(NodeError::PidNotLocal)` for foreign
    /// pids; `Err(NodeError::AlreadySubscribed)` if already live.
    /// Uses the node-default overflow policy from
    /// `NodeConfig::mailbox_overflow_default`.
    pub fn subscribe(&mut self, pid: Pid) -> Result<Mailbox, NodeError>;

    /// Subscribe with an explicit overflow policy. The
    /// `trap_exit` flag defaults to false (matching OTP
    /// process semantics).
    pub fn subscribe_with_policy(
        &mut self,
        pid: Pid,
        policy: MailboxOverflowPolicy,
    ) -> Result<Mailbox, NodeError>;

    /// Subscribe with full per-pid configuration: overflow
    /// policy, trap_exit flag, and (future) further knobs.
    pub fn subscribe_with_options(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Result<Mailbox, NodeError>;

    // -- Atomic pid + mailbox allocation --
    /// Allocate a local pid and subscribe its mailbox atomically.
    pub fn spawn_local(&mut self, options: MailboxOptions) -> (Pid, Mailbox);
    /// Allocate a local pid, subscribe its mailbox, and register it
    /// under `name` -- atomically from the caller's perspective.
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    pub fn spawn_local_named(
        &mut self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, Mailbox), NodeError>;

    // -- Sending --
    /// Send a term to the given target. OTP's `Pid ! Msg` is
    /// fire-and-forget: a send to a remote pid whose node has
    /// disconnected delivers nothing and the sender gets no
    /// notification. `Node::send` matches that posture --
    /// disconnected peers and dead local pids return `Ok(())`
    /// after a silent drop. See "Send semantics" below for the
    /// full per-target behaviour and the patterns callers use
    /// when they need delivery confirmation.
    pub fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError>;

    // -- gen:call reply helper --
    /// Reply to a previously-decoded `'$gen_call'` envelope.
    /// Routes the reply through whichever path the caller used
    /// (alias tag for the OTP-24+ remote path; bare monitor ref
    /// for the legacy local path). See `GenCallEnvelope` and
    /// the "Hosting a service" section in *Notes on shape*.
    pub fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError>;

    // -- Inbound SPAWN_REQUEST reply --
    /// Reply to a stashed inbound `SPAWN_REQUEST`, identified by
    /// its request ref (`request.ref_` from the
    /// `NodeEvent::SpawnRequest` that surfaced it). Dispatches the
    /// `SPAWN_REPLY` -- accept with the spawned pid, or refuse with
    /// a reason atom -- to the requesting peer and consumes the
    /// stashed reply slot. Replying to an unknown ref (already
    /// replied, or never requested) is a no-op. The send is
    /// best-effort: a disconnected peer drops silently. The
    /// `NodeSubstrate::reply_spawn_request` trait impl delegates here
    /// (ADR 0035, amended 2026-06-12); the trait carries an extra
    /// `requester: &Pid` for stash-free substrates, which this inherent
    /// method does not need -- it recovers the requester from its
    /// ref-keyed `SpawnRequestHandle` stash (also used by the deferred-
    /// reply timeout sweep, which has no host-supplied requester). The
    /// `Result` is presently always `Ok`.
    ///
    /// On accept, the node records what the original request asked
    /// for, mirroring OTP's `erl_create_process`: a monitor from the
    /// requester keyed by the spawn `request_id` when the request
    /// carried `monitor` (`erl_process.c:13071-13082`), and a link
    /// between the requester and the accepted pid when it carried
    /// `link` (`erl_process.c:13061-13069`). Both are independent;
    /// `spawn_opt(N, M, F, A, [link, monitor])` establishes both, and
    /// the requester then observes an EXIT signal and a DOWN. These
    /// entries are also the node's only trace of an accepted pid that
    /// never subscribes a mailbox -- see `monitor`'s `knows_local_pid`
    /// note above.
    pub fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        response: SpawnResponse,
    ) -> Result<(), NodeError>;

    // -- Links + monitors --
    /// Local link targets must be pids issued by this node. Mailbox-less
    /// issued pids are accepted for hosted process identities; fabricated
    /// same-node pids fail with `NodeError::ProcessNotAlive`.
    pub fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError>;
    pub fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError>;
    pub fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError>;
    pub fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError>;
    /// Monitor a named process `{name, target_node}`.
    pub fn monitor_named(
        &mut self,
        from: Pid,
        name: Atom,
        target_node: NodeName,
    ) -> Result<Ref, NodeError>;

    // -- Exit signal --
    /// Send an exit signal to a (local or remote) pid. If the
    /// target is a local pid, the linked Mailbox observes an
    /// Exit event.
    pub fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError>;

    /// Model OTP `erlang:exit/2` self-suicide semantics: a
    /// process calling `exit(self(), Reason)` while not trapping
    /// exits. Per OTP's "very old and *very strange* behaviour"
    /// (bif.c:1748-1763), this terminates the target even when
    /// `Reason` is `normal`. Returns `PidNotLocal` for a non-
    /// local pid. The trap-exit arm is unchanged: a trapping pid
    /// receives `{'EXIT', Self, Reason}` as a mailbox message.
    pub fn exit_self(&mut self, self_pid: Pid, reason: Term) -> Result<(), NodeError>;

    // -- Drive loop --
    /// Accept new inbound connections, dispatch inbound
    /// messages, tick outbound connections, run pool
    /// reconnect logic, process net_kernel / global protocol
    /// traffic.
    pub fn poll(&mut self, timeout: Duration) -> Vec<NodeEvent>;

    // -- Outbound peer management --
    /// Connect to a peer node by name via EPMD lookup + handshake.
    /// Returns `Ok(())` on success; the connection is accessible via
    /// the pool surface or `connect_at_addr` for direct access.
    /// (The scope doc previously described this as returning
    /// `&mut DistConnection`; the actual signature is `Result<(), NodeError>`.)
    pub fn connect(&mut self, peer: &NodeName) -> Result<(), NodeError>;

    /// Connect to a peer at a known address, bypassing EPMD.
    pub fn connect_at_addr(
        &mut self,
        peer: &NodeName,
        addr: SocketAddr,
    ) -> Result<(), NodeError>;

    pub fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError>;

    /// All peers, both accepted-inbound and dialed-outbound.
    pub fn peers(&self) -> Vec<NodeName>;

    /// Number of currently-connected peers (inbound + outbound).
    pub fn peer_count(&self) -> usize;

    // -- Hosted client construction (ADR 0025) --
    /// Build a `ProcessInfoClient` bound to a real local pid
    /// from this Node's process registry. Returns the client,
    /// the allocated pid, and its mailbox.
    pub fn start_process_info_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(ProcessInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError>;

    // -- Shutdown --
    pub fn shutdown(self) -> Result<(), NodeError>;
}

pub enum SendTarget {
    LocalPid(Pid),
    RemotePid(Pid),
    LocalName(Atom),
    RemoteName { node: NodeName, name: Atom },
    /// Send addressed to a process alias on a peer. The
    /// `Ref` is the alias produced by the peer's
    /// `erlang:alias/0,1` BIF; the wire envelope uses
    /// `DOP_ALIAS_SEND` (op 33) per `dist.h:140-183`.
    /// erly-node-blocking uses this internally to implement
    /// `reply_gen_call` for `[alias | Mref]`-tagged remote
    /// calls; callers may also use it directly when they
    /// hold an alias handed to them by a peer.
    AliasRef { peer_node: NodeName, alias_ref: Ref },
}

/// Full per-pid mailbox configuration. Used by
/// `subscribe_with_options`. The `subscribe_with_policy`
/// shorthand is `MailboxOptions { policy, trap_exit: false }`;
/// the `subscribe` shorthand reads the node-default policy
/// from `NodeConfig::mailbox_overflow_default` and keeps
/// `trap_exit: false`.
pub struct MailboxOptions {
    pub policy: MailboxOverflowPolicy,
    pub trap_exit: bool,
}

pub enum LinkTarget {
    LocalPid(Pid),
    RemotePid(Pid),
}

pub use erly_symbols::MonitorTarget;

pub struct Mailbox { /* opaque */ }

impl Mailbox {
    /// Wait for a message up to timeout. Returns
    /// `Err(MailboxError::Killed { .. })` if the subscription
    /// was terminated by a `KillSubscription` policy.
    /// The pid this mailbox belongs to.
    pub fn pid(&self) -> &Pid;

    pub fn recv(&mut self, timeout: Duration) -> Result<Option<MailboxEvent>, MailboxError>;
    /// Wait for a message with no deadline -- OTP's `receive`
    /// with no `after` clause. Returns when an event arrives or
    /// `Err(MailboxError::Killed { .. })` when the subscription
    /// is torn down; there is no timeout to elapse, so there is
    /// no third outcome. For a caller with nothing to re-check
    /// on each wake, this parks instead of ticking.
    pub fn recv_blocking(&mut self) -> Result<MailboxEvent, MailboxError>;
    /// Non-blocking check. Returns
    /// `Err(MailboxError::Killed { .. })` if the subscription
    /// was terminated by a `KillSubscription` policy.
    pub fn try_recv(&mut self) -> Result<Option<MailboxEvent>, MailboxError>;
    /// Number of pending messages currently queued.
    pub fn len(&self) -> usize;

    /// Equivalent to `len() == 0`.
    pub fn is_empty(&self) -> bool;

    /// Toggle the OTP `trap_exit` flag at runtime. When
    /// `true`, incoming EXIT signals are delivered as
    /// `MailboxEvent::Exit { from, reason }` and the
    /// subscription survives; onward propagation of the EXIT
    /// to *this* pid's other linked peers does not happen.
    /// When `false` (default, matching OTP), an incoming EXIT
    /// terminates the subscription (dead-letter, like
    /// `KillSubscription` fired) and the reason propagates
    /// outward as EXIT signals to linked peers.
    /// Cites `process_flag(trap_exit, _)` in
    /// `erlang.erl:8063-8074`.
    pub fn set_trap_exit(&mut self, trap: bool);
    pub fn trap_exit(&self) -> bool;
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
    Exit { from: Pid, reason: Term },
    MonitorDown { ref_: Ref, target: Term, reason: Term },
    GenCall { envelope: GenCallEnvelope },
    SysCall { from_pid: Pid, tag: GenCallTag, message: SystemMessage },
}
// Peer-lifecycle events (NodeUp / NodeDown) flow through `NodeEvent` from
// `Node::poll`, not through the mailbox. The blocking node never enqueues
// NodeUp or NodeDown into a pid's mailbox; those events can be added later
// if/when `net_kernel:monitor_nodes` delivery is designed for this substrate.
// See `substrate_event.rs` for the `From<MailboxEvent> for SubstrateEvent`
// bridge and the rationale comment.

pub enum NodeEvent {
    PeerConnected { node: NodeName, direction: PeerDirection },
    PeerDisconnected { node: NodeName, reason: NodeDownCause },
    InboundHandshakeFailed { peer: Option<NodeName>, error: Arc<dyn std::error::Error + Send + Sync + 'static> },
    /// An inbound `SPAWN_REQUEST` arrived (e.g. an `erpc:call`).
    /// The node has already stashed a reply slot keyed by
    /// `request.ref_`; the caller MUST reply -- accept or refuse
    /// -- via `Node::reply_spawn_request`, or the requesting peer's
    /// spawn monitor stays pending (its `spawn_request` / `erpc:call`
    /// hangs until its own timeout or the peer disconnects). There
    /// is no synchronous spawn-handler callback: every inbound
    /// request surfaces here. `request` is boxed to keep `NodeEvent`
    /// small (it carries the full arg-list term).
    SpawnRequest { request: Box<SpawnRequest> },
    NetKernelQuery { from: NodeName, query: NetKernelQueryKind },
    GlobalProtocol { phase: GlobalPhase, from: NodeName },
    /// A `Backpressure` policy crossed its `high_water` and
    /// erly-node-blocking stopped reading from the named peer's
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
    /// A caller-supplied handler callback panicked. The drive
    /// loop caught the panic, treated the triggering message as
    /// if the handler returned the documented default refuse for
    /// its kind, and continued. See "Handler panic semantics"
    /// below for the per-kind default-refuse behaviour.
    HandlerPanicked {
        kind: HandlerKind,
        context: HandlerContext,
        payload: String,
    },
    /// Inbound `DOP_GROUP_LEADER` arrived from a peer: a remote call to
    /// `erlang:group_leader/2` targeted a local pid. erly-node-blocking
    /// does not maintain per-process group_leader state internally;
    /// surfaces here so the caller can update its own process state.
    IncomingGroupLeader {
        from: Pid, // new group leader pid
        to: Pid,   // process whose group leader is being updated
    },
}

pub enum HandlerKind {
    SystemMessage,
    Global,
}

/// Identifies what triggered a handler panic. Each variant
/// carries enough context to correlate the panic with the
/// inbound message that fired the handler.
pub enum HandlerContext {
    /// `SystemMessageHandler::handle` panicked while dispatching
    /// a `sys`-protocol message from `from_pid`. The classified
    /// `SystemMessage` kind is included for diagnostic; the
    /// payload term is intentionally omitted to keep the event
    /// cheap to emit.
    SystemMessage { from_pid: Pid, message_kind: SystemMessageKind },
    /// `GlobalHandler::handle` panicked while dispatching a
    /// `global` protocol phase from `peer`.
    Global { peer: NodeName, phase_kind: GlobalPhaseKind },
}

/// Classifier for `SystemMessage` variants without the payload
/// term. Used in `HandlerContext::SystemMessage` so the event
/// stays a cheap `Copy`-shaped record.
pub enum SystemMessageKind {
    GetState,
    GetStatus,
    Resume,
    Suspend,
    Terminate,
    ReplaceState,
    ChangeCode,
    Other,
}

/// Classifier for `GlobalPhase` variants without the embedded
/// terms. Used in `HandlerContext::Global`.
pub enum GlobalPhaseKind {
    InitConnect,
    LockIsSet,
    Exchange,
    Resolved,
    InSync,
}

pub enum PeerDirection { Inbound, Outbound }

pub enum NodeDownCause {
    Closed,
    PeerNotResponding,
    TickTimeout,
    Error(String),
}

/// Convert a `NodeDownCause` into its OTP-wire-shape term representation.
/// Used by `erly-genserver-blocking` and `erly-genserver-tokio` when
/// delivering a `nodedown` reason to a monitored mailbox.
pub fn node_down_reason_term(reason: &NodeDownCause) -> Term;

// The inbound SPAWN_REQUEST value types below
// (SpawnMfa / SpawnOpts / SpawnRequest / SpawnResponse) have their
// canonical home in `erly-node-substrate` (ADR 0035), so the seam
// can model the inbound sub-protocol substrate-neutrally;
// `erly-node-blocking` re-exports them for existing import paths:
//   pub use erly_node_substrate::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
// Their shapes are shown here for reference.

pub struct SpawnMfa {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
}

pub struct SpawnOpts {
    pub link: bool,
    pub monitor: bool,
    pub priority: Option<Atom>,
    pub async_dist: Option<bool>,
    pub message_queue_data: Option<Atom>,
    pub min_heap_size: Option<u64>,
    pub max_heap_size: Option<Term>,
    pub min_bin_vheap_size: Option<u64>,
    pub fullsweep_after: Option<u64>,
    pub scheduler: Option<u64>,
    pub reply: Option<Atom>,
    pub reply_tag: Option<Term>,
    pub link_options: Option<Term>,
    pub monitor_options: Option<Term>,
    pub other: Vec<Term>,                          // unknown opts pass-through
}

pub struct SpawnRequest {
    pub from: Pid,
    pub ref_: Ref,                                 // reply key for reply_spawn_request
    pub group_leader: Pid,                         // dedicated SPAWN_REQUEST field
    pub mfa: SpawnMfa,
    pub args: Term,                                // single payload term (OTP wire shape)
    pub opts: SpawnOpts,
    pub trace_token: Option<Term>,                 // SPAWN_REQUEST_TT (op 30)
}

pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned. Reply
    /// SPAWN_REPLY with the pid plus appropriate flags.
    Accepted { pid: Pid },
    /// Refused: reply with this error reason atom. The
    /// OTP-aligned convenience (`SpawnResponse::refused_system_limit()`)
    /// is `atom("system_limit")` -- "we hit a self-imposed
    /// limit." Other OTP-canonical atoms are `badopt` and
    /// `argument_list_decode_failure`; callers may also supply
    /// a custom atom such as `unsupported`. `noproc` is **not**
    /// an OTP SPAWN_REPLY refuse atom and erly-node-blocking never
    /// emits it on this path.
    Refused { reason: Atom },
}

impl SpawnResponse {
    /// `SpawnResponse::Accepted { pid }`.
    pub fn accepted(pid: Pid) -> SpawnResponse;

    /// `SpawnResponse::Refused { reason }`.
    pub fn refused(reason: Atom) -> SpawnResponse;

    /// `SpawnResponse::Refused { reason: atom("system_limit") }`.
    pub fn refused_system_limit() -> SpawnResponse;
}

// The node stashes a `pub(crate) SpawnRequestHandle` (peer name,
// request ref, target pid, link / monitor flags) per inbound
// SPAWN_REQUEST, keyed by `request.ref_` in `pending_spawn_requests`,
// and consumes it in `reply_spawn_request`. It is a node-internal
// reply slot, not public API. There is no `Send + Sync`
// `NodeReplyHandle`: a host replies via `&mut Node` from its drive
// loop, and a worker thread that computes a reply hands it back to
// the owning thread (the ADR-0023 `NodeReplyHandle` mechanism was
// superseded by the event model, ADR 0035 "Update: ReplyHandle cut").

/// A decoded `'$gen_call'` envelope as it arrives in a
/// `Mailbox` for a named process. The wire shape, per
/// `gen.erl:231-281`, is
/// `{'$gen_call', {FromPid, Tag}, Request}` where `Tag` is
/// either a bare monitor `Ref` (local path, no alias) or the
/// cons cell `[alias | AliasRef]` (remote path, OTP 24+), including
/// `gen_server:multi_call/4`'s
/// `[[alias | AliasRef] | MonitorRef]` wrapper.
/// `try_from_term` recognises all shapes; `reply_gen_call`
/// dispatches based on which tag is present.
pub struct GenCallEnvelope {
    pub from_pid: Pid,
    pub tag: GenCallTag,
    pub request: Term,
}

pub enum GenCallTag {
    /// Local path: bare monitor reference.
    Mref(Ref),
    /// Alias-routed path (OTP 24+).
    ///
    /// `alias_ref` routes `DOP_ALIAS_SEND`; `reply_tag` is the
    /// complete tag echoed in `{Tag, Reply}`.
    Alias { alias_ref: Ref, reply_tag: Term },
}

impl GenCallEnvelope {
    /// Attempt to decode an inbound `MailboxEvent::Message`
    /// payload as a `'$gen_call'` envelope. Returns `None` if
    /// the term shape does not match.
    pub fn try_from_term(term: &Term) -> Option<GenCallEnvelope>;
}

/// Decoded inbound `sys` system message.
/// Wire shape per `sys.erl:748-758`: receivers see
/// `{system, {FromPid, Tag}, Request}`. The `Request` payload
/// is what this enum classifies; `Other` carries any shape we
/// did not recognise so callers can dispatch their own.
pub enum SystemMessage {
    GetState,
    GetStatus,
    Resume,
    Suspend,
    Terminate { reason: Term },
    ReplaceState(Term),
    ChangeCode { module: Atom, vsn: Term, extra: Term },
    /// Pass-through for any shape erly-node-blocking does not match
    /// (debug variants, third-party extensions, etc.). The
    /// raw `Request` term is provided verbatim.
    Other(Term),
}

pub trait SystemMessageHandler: Send + Sync {
    /// Return `Some(reply)` to reply to the calling process
    /// via the embedded `'$gen_call'` tag. `None` drops the
    /// message silently (peer's `sys:` call times out).
    fn handle(&self, from_pid: Pid, message: SystemMessage) -> Option<Term>;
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
    GetState,
    Other(Term),
}

pub enum NodeError {
    BindFailed { addr: SocketAddr, source: Box<dyn Error + Send + Sync + 'static> },
    InvalidConfig { reason: String },
    UnknownPid { pid: Pid },
    PidNotLocal { pid: Pid },
    AlreadySubscribed { pid: Pid },
    InvalidName,
    NameAlreadyRegistered { name: Atom, current: Pid },
    NameNotRegistered { name: Atom },
    ProcessNotAlive { pid: Pid },
    PidAlreadyRegistered { pid: Pid, existing: Atom },
    PeerNotConnected { node: NodeName },
    ConnectFailed { node: NodeName, source: Box<dyn Error + Send + Sync + 'static> },
    DispatchFailed { reason: PeerConnError },
    HandshakeFailed { source: DistBlockingError },
    Shutdown,
    ApplyUnsupported,
}
```

`ApplyUnsupported` is the `NodeSubstrate::request_apply` answer: the blocking
node is a Rust-side BEAM participant with no local VM, so it cannot evaluate an
arbitrary loaded-bytecode MFA (`io_lib:get_until` driving `erl_scan:tokens`).
The native file device's `get_until` apply-trampoline is VM-backed only ;
a blocking-node file host is never driven with a `get_until` request, so the op
fails loud rather than silently dropping the apply (which would hang the caller
awaiting its io_reply).

#### Re-exports

Every workspace type the surface above hands back or demands is nameable from
the crate root, so a consumer needs no direct dependency on the defining crate:

```text
// Identity and term vocabulary. `NodeConfig::name` / `connect` take a
// `NodeName`; `spawn_local` / `register_name` / `monitor` /
// `reply_spawn_request` deal in `Pid`, `Atom`, `MonitorTarget` and `Ref`;
// `NodeError` and `NetKernelQueryKind` carry `Atom` / `Pid` / `Term`;
// `MailboxEvent::MonitorDown` carries a `MonitorDownTarget`.
pub use erly_etf::Term;
pub use erly_node_substrate::MonitorDownTarget;
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

// Transport configuration and error types. `NodeConfig::epmd` / `tls` /
// `tls_connect` hold the first three; `PeerConnError`'s two variants carry
// the plaintext and TLS dist errors.
pub use erly_epmd_blocking::ConnectOptions as EpmdConnectOptions;
pub use erly_erldist_blocking::DistBlockingError;
pub use erly_erldist_tls_blocking::{TlsAcceptOptions, TlsConnectOptions, TlsDistBlockingError};
```

`ConnectOptions` is aliased to `EpmdConnectOptions` because the workspace has
two distinct types under that name and this doc references both: the EPMD
client's (what `NodeConfig::epmd` holds) and `erly-erldist-blocking`'s (what
`net_ticktime` is threaded into). Same disambiguation `erly-cluster-strategy`
makes.

The ADR 0025 `Node::start_X_blocking` constructors each hand back an
`XClient<NodePeerHandle>`, so the shipped families' client types are
re-exported too -- a caller that wants to store one past the `let` has to be
able to spell it, and reaching a Node-hosted client through a single
dependency is the point of the Node-bound construction surface:

```text
pub use erly_rpc::Rpc;
pub use erly_app_runtime_blocking::AppRuntimeClient;
pub use erly_code_blocking::CodeClient;
pub use erly_cprof_blocking::CprofClient;
pub use erly_eprof_blocking::EprofClient;
pub use erly_file_blocking::FileClient;
pub use erly_fprof_blocking::FprofClient;
pub use erly_global_blocking::GlobalClient;
pub use erly_instrument_blocking::InstrumentClient;
pub use erly_msacc_blocking::MsaccClient;
pub use erly_net_kernel_blocking::NetKernelClient;
pub use erly_pg_blocking::PgClient;
pub use erly_port_info_blocking::PortInfoClient;
pub use erly_process_info_blocking::ProcessInfoClient;
pub use erly_supervisor_blocking::SupervisorClient;
pub use erly_sys_blocking::SysClient;
pub use erly_system_info_blocking::SystemInfoClient;
pub use erly_trace_blocking::TraceClient;
```

A family added to the `start_X_blocking` sweep adds its client re-export in
the same commit. The client's *own* error and reply types stay behind that
family's crate: this crate hands back the client, not its vocabulary.

Plus `DistConnection` (from `erly-erldist-blocking`) and the
`SpawnMfa` / `SpawnOpts` / `SpawnRequest` / `SpawnResponse` set (from
`erly-node-substrate`), both already re-exported and documented above.

### Hosting client-state machines

Per ADR 0022, every client-style crate that synthesises caller
identity (today `erly-rpc`; tomorrow live-node `-live`
wrappers that own initiator-side state machines) ships two
constructors:

- A **standalone** constructor that fabricates a `self_pid` --
  used when the caller has no `Node`. Lives on the client
  crate as `Rpc::new` / `XLive::connect`.
- A **Node-bound** constructor that borrows a real local pid
  from a hosting Node and binds the client state machine to it.
  Per ADR 0025, this entry point lives on `erly-node-blocking` (not on
  the client crate), since the client crates sit at layer 4 / 5
  and `erly-node-blocking` at layer 7 -- the dep can only run downward.
  Each family gets a `Node::start_X` method that allocates a
  fresh local pid via the process registry, wires the client
  state machine to the Node-owned adapter, and returns
  `(Client, Pid)` so the caller can `recv` on the mailbox.

The Node-bound side calls `Node::allocate_client_pid` (or an
equivalent registry primitive) to get a freshly-allocated pid
with a fresh `Mailbox`. The returned pid is registered with the
process registry, so peer-side `process_info(Pid, ...)` over
RPC sees a real live entry; replies addressed at that pid land
in the mailbox; IO traffic addressed at the same pid (via
`group_leader: self_pid` on the wire) also lands in the same
mailbox. When the client state machine is dropped, the Node
treats it as that process terminating (reason `normal`): it
fires EXIT to linked pids and DOWN to monitoring pids -- local
mailboxes and remote peers alike (wire `EXIT` / `MONITOR_P_EXIT`
while the connection is up) -- sends `DEMONITOR_P` to the
targets of the monitors the pid itself held, and clears the
link / monitor registries. This mirrors OTP's process-exit
signal fan-out (`erl_process.c:13551-13980`,
`erts_proc_exit_*`). The registry treats client-allocated pids
the same way it treats caller-subscribed pids on the
lifecycle axis.

The hosting design lets `block_call`'s default `Gleader: self_pid`
be honest under the Node-bound path: the pid is real, the
mailbox is real, IO arrives as messages. The standalone path
keeps the no-op-fallback shape covered in
`docs/by-design.md` -- the rpc Gleader points at a fabricated
pid that nobody listens on. Both shapes are valid; the
constructor chosen by the caller determines which one
applies.

#### Canonical Node-bound construction surface

**Shipped:** `Node::start_rpc` (the bare RPC client),
`Node::start_process_info_blocking` (the representative owned-adapter
`-blocking` family), and the first batch of the cross-family sweep --
`Node::start_app_runtime_blocking`, `Node::start_code_blocking`,
`Node::start_cprof_blocking`, `Node::start_eprof_blocking`,
`Node::start_file_blocking`, `Node::start_fprof_blocking`,
`Node::start_global_blocking`, `Node::start_instrument_blocking`,
`Node::start_msacc_blocking`, `Node::start_net_kernel_blocking`,
`Node::start_pg_blocking`, `Node::start_port_info_blocking`,
`Node::start_supervisor_blocking`, `Node::start_sys_blocking`,
`Node::start_system_info_blocking`, `Node::start_trace_blocking`.
All are part of the current Public surface.

**Forward-declared (ship per-family on demand):** the remaining
`-live` families listed below. Per ADR 0025's sequencing they land
one at a time when the first Node-hosted caller asks for a given
family -- each is a thin shim over the shared `start_client_parts`
helper plus a downward dep on that family's crate. They are not
built up front (no caller hosts them yet, and ~17 speculative
deps on `erly-node-blocking` would contradict the ADR's own sequencing).
The per-family lines below are the forward declaration of the API
shape, not the current surface.

Per ADR 0025 (and its 2026-05-21 amendment, which grounded the
design against the code and corrected the original "short shim, no
prerequisites" framing), `erly-node-blocking` exposes one constructor
method per hostable owned-adapter client family. Each method:
allocate a client pid + mailbox via `NodeCore::allocate_client_pid`,
build the family's `Rpc` with that pid via the new
`Rpc::with_self_pid` (so the wire identity is a real registered
pid), construct a `NodePeerHandle` (an internal `Adapter` impl over
`Rc<RefCell<NodeCore>>` that split-routes inbound -- RPC replies to
the client, all other events to the Node's `route_dist_event`), and
hand it to the family's existing `with_adapter`. See the ADR
amendment for the full driving-model, interior-mutability, and
split-routing rationale.

The real signatures take a target `&NodeName` (a Node is
multi-peer), are fallible (the peer may not be connected), and
return the allocated `Mailbox` alongside the `Pid`:

- `Node::start_rpc(&mut self, peer: &NodeName, spawn_negotiated: bool)
  -> Result<(Rpc, NodePeerHandle, Pid, Mailbox), NodeError>`
  -- the canonical RPC client (returns the handle too, since a bare
  `Rpc` has no adapter to drive).
- The `-live` families return
  `Result<(XLive<NodePeerHandle>, Pid, Mailbox), NodeError>` and
  derive `spawn_negotiated` from the peer's negotiated DFlags. The
  per-family lines below show the family shape, not the literal
  full signature:
- `Node::start_app_runtime_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(AppRuntimeClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_cluster_blocking(&self) -> (ClusterClient, Pid)`
- `Node::start_code_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(CodeClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_cprof_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(CprofClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_eprof_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(EprofClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_file_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(FileClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_fprof_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(FprofClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_global_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(GlobalClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_instrument_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(InstrumentClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_msacc_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(MsaccClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_net_kernel_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(NetKernelClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_persistent_term_blocking(&self) -> (PersistentTermClient, Pid)`
- `Node::start_pg_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(PgClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_port_info_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(PortInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_process_info_blocking` -- **shipped** (see above);
  `(&mut self, peer: &NodeName) -> Result<(ProcessInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_supervisor_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(SupervisorClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_sys_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(SysClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_system_info_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(SystemInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError>`
- `Node::start_trace_blocking` -- **shipped**;
  `(&mut self, peer: &NodeName) -> Result<(TraceClient<NodePeerHandle>, Pid, Mailbox), NodeError>`

The adapter-borrow shape ADR 0025 deferred is resolved (amendment):
`NodePeerHandle`, an `Adapter` impl over `Rc<RefCell<NodeCore>>`,
internal to `erly-node-blocking`. Node-hosted clients are `!Send`
(single-threaded by design; cross-thread use is the actor pattern,
not shared locking). New owned-adapter client families adopt the
same `Node::start_X` (where `X` is the capability name, optionally
suffixed `_blocking` for clarity when the capability ships both
runtimes) pattern from day one.

**Out of scope for `start_X`:** borrow-based, `Session`-style
crates that take `&mut Adapter` rather than owning one (no
`with_adapter(A, Rpc, PeerInfo)` seat) -- confirmed for
`erly-cover-blocking`, and the same test applies to
`erly-cluster-blocking` when it ships. These follow `erly-cluster`'s
borrow model, which ADR 0024/0025 already exclude. The
`start_cluster_blocking` line above is provisional pending that crate's
shape.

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
   `erly_symbols::Ref::new(node, creation, &[u32; 3])`. Both
   live under the `Node` mutably; allocations are O(1). The
   registry exposes `allocate_client_pid()` so the Node-bound
   constructor methods (`Node::start_rpc`, `Node::start_X_blocking`;
   see *Canonical Node-bound construction surface* above) can
   borrow a real local pid with a fresh `Mailbox` -- the
   Node-bound half of the ADR 0022 two-constructor pattern,
   hosted on `erly-node-blocking` per ADR 0025.

2. **Mailbox manager.** Per-pid `VecDeque<MailboxEvent>` plus a
   wakeup signal. `Node::subscribe(pid)` hands the caller a
   `Mailbox` that drains its slot. Unbounded by default --
   matches OTP's mailbox semantics
   (`erts/emulator/beam/erl_message.c::queue_messages` performs
   no bounds check on enqueue; only an exiting receiver drops).
   Pressure propagates to the sender via TCP receive-window
   backpressure -- once our kernel buffer saturates, the peer's
   dist port queue crosses `erts_dist_buf_busy_limit` per
   `dist.c:3650-3653` and reports `busy_dist_port`, which
   suspends the peer-side sender. Caller-configurable policy
   via `MailboxOverflowPolicy`: `Unbounded` (default),
   `Backpressure` (TCP-level pause achieved by not reading from
   the socket; equivalent in effect to the peer entering
   `busy_dist_port`), `KillSubscription` (analogous to OTP's
   `process_flag(max_heap_size, #{kill => true})` per
   `erts/preloaded/src/erlang.erl:8131-8141` -- fires EXIT /
   DOWN signals and dead-letters the subscription).

3. **Peer registry.** `PeerRegistry` (`HashMap<NodeName, PeerEntry>`)
   tracking both inbound (accepted) and outbound (dialled) connections
   in one map. `PeerEntry` carries the negotiated `DFlags` and the
   live `PeerConn` (plaintext or TLS). Direction is surfaced on the
   `PeerConnected` / `PeerDisconnected` events rather than stored on
   the entry; the registry is direction-agnostic to the rest of the
   node.

4. **Net_kernel responder.** Matches inbound `REG_SEND`
   envelopes addressed to the atom `net_kernel`. For each
   understood shape, emits a `NodeEvent::NetKernelQuery` and
   either responds (Participate) or no-ops (Minimal). The peer
   side's `dist_ctrlr` registration is **intra-node on the
   peer** -- the erly-node-blocking never sees that envelope on the
   wire (verified against `net_kernel.erl`'s
   `handle_info({dist_ctrlr, ...}, ...)` clause). Likewise the
   peer's `monitor_nodes` bookkeeping moved into the emulator
   (`net_kernel.erl:468-481`); erly-node-blocking does not implement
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
   without giving callers anything actionable; if a use
   case for observing them surfaces, the right move is to
   add a `GlobalPhase::Other(Term)` variant rather than
   enumerate the full set.

   Dispatch per `GlobalStrategy`:
   - `HonestStub` responds to `InitConnect` with
     `{init_connect_ack, OurNode, HisTag, MyTag}` (OTP 26+
     per `global.erl:1849-1855`) followed immediately by
     `{in_sync, OurNode, true}` (which removes us from the
     peer's `{pending, OurNode}` map per `global.erl:1302`).
     All other phases are dropped silently. The init_connect_ack
     is now implemented; the broader consensus protocol (lock /
     exchange / resolved) stays deferred.
   - `Refuse` drops every phase. The peer's
     `global_name_server` keeps us in `{pending, OurNode}`
     until cancellation; some peer-side logging may surface.
   - `Custom` delegates each phase to the caller-supplied
     `GlobalHandler::handle` and acts on the returned
     `GlobalResponse`.

6. **SPAWN_REQUEST event.** When inbound bytes are decoded
   into a `SPAWN_REQUEST` / `SPAWN_REQUEST_TT` envelope per
   `dist.c:2884-3009`, the decoder enforces the same wire-shape
   validation OTP enforces (lines 2912-2928):
   - `Ref` external-ref check;
   - `From` external-pid check;
   - `GL` pid check (local **or** external pid accepted);
   - `MFA` 3-tuple with atom / atom / small-int.
   Validation failure surfaces as `DecodeError::InvalidSpawnRequest`
   and tears down the dist connection (OTP does the same via
   `goto invalid_message`). On a valid request the node
   **auto-defers**: it stashes a `pub(crate) SpawnRequestHandle`
   reply slot keyed by `request.ref_` in `pending_spawn_requests`
   and surfaces `NodeEvent::SpawnRequest { request }` to the
   caller's drive loop (ADR 0035). There is no synchronous
   `SpawnHandler` callback. The caller decides accept / refuse /
   dispatch and replies with `Node::reply_spawn_request(&request.ref_,
   response)`, which dispatches the corresponding
   `SPAWN_REPLY` / `SPAWN_REPLY_TT` and consumes the stashed slot.
   The reply tuple carries a `flags` field; the flag bits
   (`dist.h:185-186`) are `LINK = 1`, `MONITOR = 2`. On
   `SpawnResponse::Accepted`, the flags are derived from the
   request's `SpawnOpts { link, monitor }` (and, when monitor was
   requested, the accepted-spawn monitor is recorded keyed by the
   request ref so the local pid's exit fires the wire
   `MONITOR_P_EXIT` that `erpc:call/4` reads its result from).
   On `SpawnResponse::Refused { reason }`, the flags field is `0`
   (OTP sends `make_small(0)` at `dist.c:2974`).

   Because there is no installed handler, a Node with **no
   spawn-handling caller** no longer auto-refuses an inbound
   request: it stashes the slot and surfaces the event, and if the
   caller never replies the requesting peer's `spawn_request` /
   `erpc:call` hangs until its own timeout or the peer disconnects
   (at which point `on_peer_disconnect` prunes the stash entry).
   This is exactly OTP's behaviour for an unanswered `spawn_request`.
   Callers that want stale stash entries auto-refused can set
   `NodeConfig::spawn_defer_timeout: Option<Duration>` (default
   `None`); see the `NodeConfig` block and the field doc.

7. **Acceptor loop.** Each `poll` call drains any pending TCP
   accepts from the listener, drives the inbound handshake (per
   `dist_util.erl:202-241`) through `erly-erldist-blocking`'s
   acceptor flow, registers the resulting connection in the
   peer registry, and emits the matching `PeerConnected`
   `NodeEvent`. Handshake failures (bad cookie, version
   mismatch, missing mandatory flag) surface as
   `InboundHandshakeFailed` carrying the typed error as an
   `Arc<dyn Error + Send + Sync>` -- it downcasts directly to
   `DistBlockingError` on the plaintext listener and to
   `TlsDistBlockingError` on the TLS one; the simultaneous-
   connect tiebreak refusal, which has no transport error
   behind it, carries a synthesised `io::Error`. The inbound
   socket is closed without adding to the registry.

### Handler panic semantics

The two caller-supplied handler traits --
`SystemMessageHandler` and `GlobalHandler` -- are user-facing
input at the framework boundary, the same posture that
`stewardship/resilience.md` describes for parser input: degrade
gracefully, do not bring the framework down. Real services will
eventually have a handler bug; erly-node-blocking's job is to keep the
node serving the rest of its subscriptions and peers while
surfacing the panic so the operator can fix it.

The drive loop (inside `poll`) wraps each handler invocation in
`std::panic::catch_unwind`. On a caught panic:

- A `NodeEvent::HandlerPanicked { kind, context, payload }` is
  enqueued onto the pending-events queue. `payload` is the
  `to_string()`-rendered panic payload extracted from the
  `Box<dyn Any + Send>` returned by `catch_unwind` (string-typed
  payloads pass through; non-string payloads render as
  `"non-string panic payload"`).
- The triggering message is treated as if the handler returned
  the documented default for its kind. The per-kind default
  behaviour is:
  - **`SystemMessageHandler`.** Treated as `None` (no reply).
    The peer's `sys:get_state` / `sys:get_status` call times
    out, matching the no-handler-installed default. The peer
    does not observe a malformed reply or a closed connection.
  - **`GlobalHandler`.** Treated as `GlobalResponse::Disconnect`
    -- the `global` protocol's "this exchange is unrecoverable"
    response. Per the global state machine
    (`global.erl:1302+`), a peer that fails to receive an
    `in_sync` or other expected reply will time out and treat
    us as a non-participant; an explicit disconnect surfaces
    the failure more promptly. This is asymmetric with the
    `SystemMessage` case (which falls through to a silent drop)
    because the `global` protocol is the one where a silent
    drop keeps the peer's `global_name_server` waiting for us
    indefinitely. Disconnect ends the wait cleanly.

The Node continues running. Other subscriptions, other peers,
and other `poll`-driven work are unaffected. A handler that
panics on *every* invocation will produce a steady stream of
`HandlerPanicked` events plus the per-kind default fallbacks; the
operator's job is to read the events, find the bug, and ship a
fix. erly-node-blocking does not rate-limit or suppress repeated
panics; that policy choice belongs to the caller's
observability surface.

This posture follows `stewardship/resilience.md`: fail fast on
framework-level invariant violations (which a caller
handler's bug is not), degrade gracefully on user-facing input
(which a handler callback's panic is). A handler is caller
code crossing the framework boundary; the same forgiveness the
foundation crates extend to malformed wire bytes applies here.

### Send semantics

OTP's `Pid ! Msg` is fire-and-forget: a send to a remote pid
whose node has disconnected silently drops; a send to a dead
local pid silently drops; the sender receives no notification
in either case unless they explicitly monitor the target.
This matches OTP's `!` semantics: a send to a dead or unknown
process is a no-op the sender cannot observe locally. erly-node-blocking
mirrors this end-to-end.

Per-target disconnected / dead behaviour:

- **`SendTarget::LocalPid(pid)` to an unsubscribed or dead
  local pid.** Returns `Ok(())`; the message is silently
  dropped. Matches OTP's local `!` to a dead pid.
- **`SendTarget::RemotePid(pid)` to a disconnected peer.**
  Returns `Ok(())`; the message is silently dropped. The peer
  registry has no entry for the pid's node; erly-node-blocking does
  not attempt to re-dial. Matches OTP's remote `!` after the
  peer's node has disconnected.
- **`SendTarget::RemoteName { node, name }` to a disconnected
  node.** Returns `Ok(())`; the message is silently dropped.
  Same as `RemotePid`.
- **`SendTarget::AliasRef { peer_node, alias_ref }` to a
  disconnected peer.** Returns `Ok(())`; the message is
  silently dropped. The alias is opaque to erly-node-blocking beyond
  routing; the peer's `erlang:unalias/1` or peer disconnection
  invalidates it.
- **`SendTarget::LocalName(atom)` resolving to an
  unregistered atom.** Returns `Err(NodeError::NameNotRegistered)`.
  This is the one shape where `send` surfaces an error rather
  than silently dropping: the caller asked for a name that
  is not in the registry, and that is a *local lookup
  failure* (synchronous, fully observable to the caller),
  not a delivery failure. Matches OTP's `RegName ! Msg`,
  which raises a `badarg` when `RegName` is not currently
  registered on the local node.

Callers needing delivery or reply confirmation use the
existing patterns:

- **Peer-down notification.** Call `Node::monitor` against the
  peer pid or peer node before sending. A peer-down condition
  fires `MailboxEvent::MonitorDown { reason: NodeDownCause
  }`; the caller observes the down event and decides
  whether to retry, fail the request, or surface the failure
  upward.
- **Synchronous reply confirmation.** Use the `erly-rpc`
  call / cancel pattern. `erly-rpc` wraps the
  send-and-await-reply shape and surfaces a typed error when
  the reply does not arrive within the caller's timeout.

This is deliberately the OTP-faithful surface, not the
"obviously safer" surface. Returning `Err(PeerNotConnected)`
from `send` would force every caller to handle a case OTP
itself does not surface, and would still not solve the
delivery-confirmation problem (a peer that disconnects *after*
`send` returns `Ok(())` still drops the message). The right
shape for "did this message land?" is monitor-or-rpc.

### `poll`

A single call sequences:

1. Drain pending TCP accepts and drive their handshakes
   (`accept_pending`, bounded by the call deadline).
2. Snapshot the pollable peer set (`pollable_peers`, after applying
   backpressure) and read each established peer's socket once in its
   own `borrow_mut` scope (`poll_peer`), translating adapter events
   into node-level dispatch (inbound message delivery to mailboxes,
   net_kernel / global responder dispatch, SPAWN_REQUEST handler
   dispatch). Inbound and outbound peers share one registry and are
   polled uniformly.
3. Sweep stale spawn-defer requests if `spawn_defer_timeout` is
   configured and the cached sweep deadline has elapsed.
4. Drain `pending_events` and return them.

`poll` returns as soon as one event is available *or* the
timeout elapses, whichever comes first, mirroring
`erly-erldist-blocking::DistConnection::poll`'s contract.

### `connect`

Establishes an outbound dist connection to the named peer directly
(no pool layer). `Node::connect` returns `Result<(), NodeError>`: on
success the peer is inserted into the shared `PeerRegistry` and a
`PeerConnected` event is queued; on failure the typed handshake error
surfaces as `NodeError::ConnectFailed { node, source }`. The blocking
handshake runs against the node's own cookie / handshake identity /
TLS config (`tls_connect` selects the TLS outbound path; otherwise
`erly-erldist-blocking::connect`). Callers route subsequent traffic
through `Node::send` / the `Node::start_X_blocking` client
constructors, which look the peer up in the registry; there is no
returned connection handle to drive directly.

### Dist opcode coverage

The wire opcodes erly-node-blocking decodes and emits as a real cluster
peer. The list comes verbatim from `dist.h:140-183`; "handled"
means the opcode flows through the dispatch loop with the
documented mailbox / responder / handler behaviour at v0.1.

Handled inbound + outbound:

- `DOP_LINK` (1) -- peer links to one of our pids; recorded in
  our per-pid link set. We emit outbound when `Node::link`
  targets a remote pid.
- `DOP_SEND` (2), `DOP_SEND_TT` (12), `DOP_SEND_SENDER` (22),
  `DOP_SEND_SENDER_TT` (23) -- pid-addressed message
  delivery. Inbound payload is enqueued on the addressed
  pid's `Mailbox` as `MailboxEvent::Message`.
- `DOP_EXIT` (3), `DOP_EXIT_TT` (13), `DOP_PAYLOAD_EXIT` (24),
  `DOP_PAYLOAD_EXIT_TT` (25) -- exit signal arrived for one
  of our pids. With `trap_exit = false`, terminates the
  subscription and propagates outward. With `trap_exit =
  true`, delivers `MailboxEvent::Exit` and the subscription
  survives.
- `DOP_UNLINK` (4) -- only seen inbound when the peer
  failed to negotiate `DFLAG_UNLINK_ID`; with the 26+
  mandatory floor we use the `DOP_UNLINK_ID` family
  outbound but accept the legacy form inbound for
  defensive reasons.
- `DOP_REG_SEND` (6), `DOP_REG_SEND_TT` (16) -- atom-
  addressed message. Routed through the named-process
  registry; falls through to the `net_kernel` / `global`
  responders if the atom matches.
- `DOP_GROUP_LEADER` (7) -- peer asks us to set group
  leader for one of our pids. Surfaced as
  `NodeEvent::IncomingGroupLeader { from, to }` so the
  caller can update its own per-process state; erly-node-blocking
  does not maintain a group-leader slot internally.
- `DOP_EXIT2` (8), `DOP_EXIT2_TT` (18), `DOP_PAYLOAD_EXIT2` (26),
  `DOP_PAYLOAD_EXIT2_TT` (27) -- `exit/2` BIF analogue
  (the form used by `erlang:exit(Pid, kill)`). Same
  delivery path as `DOP_EXIT`; the `kill` reason is
  untrappable (delivered as `MailboxEvent::Exit` only when
  `trap_exit` is set AND the reason is not literal `kill`,
  matching the `process_flag(trap_exit, _)` contract).
- `DOP_MONITOR_P` (19), `DOP_DEMONITOR_P` (20) -- peer
  monitors / cancels monitor of one of our pids. Tracked
  against the pid's monitor-by set.
- `DOP_MONITOR_P_EXIT` (21), `DOP_PAYLOAD_MONITOR_P_EXIT` (28)
  -- our pid received notification that a peer pid we
  monitored died. Delivered as
  `MailboxEvent::MonitorDown`.
- `DOP_SPAWN_REQUEST` (29), `DOP_SPAWN_REQUEST_TT` (30) --
  peer asks us to spawn. Surfaced as `NodeEvent::SpawnRequest`;
  the caller replies via `Node::reply_spawn_request`.
- `DOP_SPAWN_REPLY` (31), `DOP_SPAWN_REPLY_TT` (32) --
  peer replies to a `SPAWN_REQUEST` we sent. Inbound is the
  load-bearing direction for this crate (peers asking us to
  spawn). Outbound spawn-then-call is already available via
  `erly-rpc`'s call mechanism (modern OTP `rpc:call/4` uses
  `spawn_request` internally); a direct `Node::spawn`
  convenience API is not exposed at v0.1 because the RPC
  path covers the caller need.
- `DOP_UNLINK_ID` (35), `DOP_UNLINK_ID_ACK` (36) -- the
  OTP 26+ monotonic-unlink protocol. Mandatory under
  `DFLAG_UNLINK_ID`; erly-node-blocking implements the full
  request/ack roundtrip.

Deferred inbound (typed `DecodeError::UnsupportedOpcode`
surfaces as `PeerDisconnected { reason: Error(_) }`):

- `DOP_ALIAS_SEND` (33), `DOP_ALIAS_SEND_TT` (34) --
  alias receive paths. The asymmetric handling above
  explains the encode-only stance: aliases require a
  parallel registry alongside the per-pid mailboxes that
  v0.1's surface does not have. The `_TT` form inherits
  this rejection; the trace token would arrive attached to
  a message we cannot route.
- `DOP_ALTACT_SIG_SEND` (37) -- alias-targeted non-exit
  sub-case only (the RPC-reply carrier). No alias registry
  exists on the Rust side, so an alias-targeted AltactSigSend
  that is not an RPC reply is silently dropped (same stance as
  inbound `DOP_ALIAS_SEND`). Pid-targeted and Name-targeted
  sub-cases (both `is_exit=false` message delivery and
  `is_exit=true` exit-signal delivery) are handled in
  `route_dist_event` via the existing `dispatch_send_message`,
  `dispatch_reg_send`, and `dispatch_exit2_to_local` paths.
  OTP encode side: `erts/emulator/beam/dist.c:1646`; flag
  bits defined in `dist.h:188-192`.

For the outbound side, the `SendTarget::AliasRef` variant is
the caller-facing entry point: when erly-node-blocking holds an
alias `Reference` handed to it by a peer (typically the
`[alias | Mref]` tag inside a `'$gen_call'` envelope), it
encodes the outbound message as `DOP_ALIAS_SEND` (op 33).

Inbound `DOP_ALIAS_SEND` is handled for the RPC-reply path:
`NodeCore::is_rpc_reply` routes it to the hosted client's
`Rpc` (the alias `Ref` in the message names the client's
outstanding request reference). This covers the OTP 24-27
gen_server/rpc reply carrier. General-purpose inbound alias
delivery (a peer sending to an alias this node minted via
`erlang:alias/0,1`) is deferred: erly-node-blocking's process model
does not yet mint outbound aliases, so no such inbound
carrier arises in the exercised shape.

### Trace-token (`_TT`) pass-through

erly-erldist surfaces every `_TT` opcode by collapsing it
onto the non-TT `DistMessage::*` variant with a
`trace_token: Option<Term>` field carrying the decoded
sequential-trace token (see the trace-token enumeration in
erly-erldist's scope doc). erly-node-blocking accepts every `_TT`
opcode the codec accepts -- decoding does not fault on the
trace-token form -- and routes the message through the
same dispatch path as its non-TT sibling. The token itself
is **not interpreted** by erly-node-blocking; the dist layer is
the canonical source of the typed shape and v0.1 carries
the term opaquely.

`SpawnRequest` is the one inbound surface that surfaces
the token directly to a caller: the `SpawnRequest`
struct (delivered by `NodeEvent::SpawnRequest`) carries
`trace_token: Option<Term>` so a caller implementing
distributed tracing sees it.
The other inbound paths flow through `MailboxEvent`
(`Message`, `Exit`, `MonitorDown`) and `MailboxEvent`
does not carry a trace-token field in v0.1; the token is
dropped on entry to the mailbox queue. Engineering reason:
plumbing the token through every mailbox event widens the
envelope shape for a payload that the typical subscriber
ignores; the callers who care (distributed-tracing
agents) want a different ingestion surface anyway (likely
a `Node::subscribe_trace_events()` channel that surfaces
the dist-level event with its token, decoupled from the
mailbox path). The `NodeEvent::SpawnRequest` surface does
carry the token because the event already delivers a
structured request value where the `Option<Term>` field is
free.

For outbound messages, when erly-node-blocking synthesises a
message on its own (e.g., a `SystemMessage` responder
reply, a `SpawnReply` dispatched by `reply_spawn_request`),
the trace-token field on the outgoing `DistMessage`
defaults to `None` and the non-TT opcode is emitted. v0.1
does not auto-propagate inbound tokens through synthesised
replies; doing so would couple erly-node-blocking to a tracing
model it does not own. A caller that wants the inbound
token echoed in a synthesised reply does it explicitly in
the handler. Future work: a typed `TraceToken`
newtype plus a `MailboxEvent` widening would land alongside
the `Node::subscribe_trace_events()` shape sketched above.

### DFLAG advertisement set

erly-node-blocking advertises a precise dflag set during the inbound
handshake; the set per mode is fixed by `dist.hrl`'s
mandatory macros plus the modes' visibility decision. The
verbatim definitions live at
`~/github/erlang/otp/lib/kernel/include/dist.hrl:27-94`.

Mandatory (always set, both modes):

- `DFLAG_EXTENDED_REFERENCES` (16#04)
- `DFLAG_FUN_TAGS` (16#10)
- `DFLAG_EXTENDED_PIDS_PORTS` (16#100)
- `DFLAG_NEW_FUN_TAGS` (16#80)
- `DFLAG_EXPORT_PTR_TAG` (16#200)
- `DFLAG_BIT_BINARIES` (16#400)
- `DFLAG_NEW_FLOATS` (16#800)
- `DFLAG_UTF8_ATOMS` (16#10000)
- `DFLAG_MAP_TAG` (16#20000)
- `DFLAG_BIG_CREATION` (16#40000)
- `DFLAG_HANDSHAKE_23` (16#01000000)

Mandatory at the OTP 26+ floor (always set under the
configured peer-OTP range):

- `DFLAG_V4_NC` (16#04 bsl 32)
- `DFLAG_UNLINK_ID` (16#02000000)

Opportunistic (advertised; the peer chooses to negotiate
or not):

- `DFLAG_DIST_HDR_ATOM_CACHE` (16#2000) -- atom-cache
  framing on the wire. Negotiable; erly-node-blocking uses it when
  the peer does.
- `DFLAG_FRAGMENTS` (16#00800000) -- large-message
  fragmentation. Advertised in both hidden and visible modes:
  `mode_dflags` builds on `DFlags::default()`, which now sets
  `DFlag::Fragments`, and `erly-erldist` carries the outbound
  fragmentation path. Negotiated with the peer when it offers
  the flag.
- `DFLAG_SPAWN` (16#01 bsl 32) -- enables the
  `DOP_SPAWN_REQUEST` family. erly-node-blocking advertises this
  because we handle inbound SPAWN_REQUEST.
- `DFLAG_EXIT_PAYLOAD` (16#400000) -- payload variants of
  exit signals. erly-node-blocking advertises and accepts all
  four inbound forms (`DOP_EXIT` / `DOP_EXIT2` /
  `DOP_PAYLOAD_EXIT` / `DOP_PAYLOAD_EXIT2`). Outbound emission
  honours the flag on both exit-signal families: the link-death
  propagation path (`propagate_exit_from_kill`) emits
  `DOP_PAYLOAD_EXIT` (op 24) when the peer negotiated the flag,
  falling back to legacy `DOP_EXIT` (op 3); the direct
  `Node::exit`-to-remote path (`erlang:exit/2` analogue) emits
  `DOP_PAYLOAD_EXIT2` (op 26) when the peer negotiated the flag,
  falling back to legacy `DOP_EXIT2` (op 8) -- matching OTP's
  `erts_dsig_send_exit2` (dist.c:1786-1802). The `noproc`-back
  path (inbound `DOP_LINK` to a dead local pid) honours the flag
  too: OTP answers that case through `erts_dsig_send_exit`
  (dist.c:1771-1784), the same dflag-aware helper the link-death
  path uses.
- `DFLAG_SEND_SENDER` (16#80000) -- `DOP_SEND_SENDER`
  variant for sends that carry an explicit sender pid.
  erly-node-blocking advertises and accepts both inbound variants.
  Outbound, the pid-addressed send paths honour the flag: a
  remote-pid `Node::send` and the legacy-Mref `reply_gen_call`
  path emit `DOP_SEND_SENDER` (op 22) when the peer negotiated
  the flag, falling back to legacy `DOP_SEND` otherwise --
  matching OTP's `erts_dsig_send_msg` (dist.c:1683-1691), which
  flips `sender_id` from `am_Empty` to the real sender pid under
  the flag. The sender carried is the node's own synthetic pid
  (`peek_or_synthetic_pid`), the same `from` the sibling
  `DOP_REG_SEND` / `DOP_ALIAS_SEND` paths already declare for
  node-originated sends -- these are node-level sends with no
  owning process, so no per-process sender exists to thread.
- `DFLAG_BIG_SEQTRACE_LABELS` (16#100000) -- large
  seq_trace labels. Forwarded verbatim through the
  decode path; erly-node-blocking does not interpret seq_trace
  but does not reject it either.
- `DFLAG_MANDATORY_25_DIGEST` (16#04000000) -- accepted
  as the shorthand for the OTP-25 mandatory set per
  `dist.hrl:65-78`. erly-node-blocking advertises.
- `DFLAG_ALIAS` (16#08 bsl 32) -- alias send/receive.
  erly-node-blocking advertises (it is in `DFlags::default()` as
  part of `DFLAG_DIST_HOPEFULLY`). Inbound `DOP_ALIAS_SEND`
  (op 33) is handled for the RPC-reply path: `is_rpc_reply`
  routes it to the hosted client's `Rpc` (the alias Ref
  names the client's outstanding request). Outbound
  `SendTarget::AliasRef` emits `DOP_ALIAS_SEND` for the
  callee-side `reply_gen_call` path. General-purpose inbound
  alias routing (a peer sending to an alias we minted) is
  deferred; the current process model does not mint
  outbound aliases, so no such inbound carrier arises in
  the exercised shape.
- `DFLAG_ALTACT_SIG` (16#20 bsl 32) -- OTP-28+ alternative-
  action signal API. erly-node-blocking advertises (it is in
  `DFlags::default()` as part of `DFLAG_DIST_HOPEFULLY`;
  `dflags.rs:399-405`). Inbound `DOP_ALTACT_SIG_SEND`
  (op 37) is handled: the alias-targeted non-exit sub-case
  routes to the hosted client's `Rpc` via `is_rpc_reply`
  (modern OTP-28+ peers carry the alias reply this way), and
  the Pid-targeted / Name-targeted sub-cases (both send-style
  and exit-signal style) are dispatched the same as their
  `Send` / `RegSend` / `Exit2` analogues. Alias-targeted
  sub-cases that are not RPC replies are deferred (no alias
  registry on the Rust side). Outbound op 37 is emitted by
  `erly-rpc` when the peer negotiated the flag.

Mode B vs Mode C difference:

- `DFLAG_PUBLISHED` (16#01) -- set in Mode C, cleared in
  Mode B per `dist_util.erl:148-158`.

Not advertised:

- `DFLAG_NAME_ME` (16#02 bsl 32) -- dynamic node name
  request. Deferred per Open question 10.
- `DFLAG_NATIVE_RECORDS` (16#40 bsl 32) -- OTP-side record
  awareness. Out of domain (we are not Erlang code).
- `DFLAG_ATOM_CACHE` (16#02), `DFLAG_HIDDEN_ATOM_CACHE` (16#40),
  `DFLAG_SMALL_ATOM_TAGS` (16#4000), `DFLAG_UNICODE_IO` (16#1000),
  `DFLAG_DIST_MONITOR` (16#08), `DFLAG_DIST_MONITOR_NAME` (16#20)
  -- legacy / superseded flags either folded into the
  mandatory-25 digest or pre-handshake-23 holdovers.
  Mandatory-25 covers what the peer needs.

### `process_info` responder semantics

When a peer issues `gen_server:call({rex, OurNode}, {call,
erlang, process_info, [OurPid, Item | ItemList], Gleader})`,
erly-node-blocking's `dispatch_rex` decodes the `'$gen_call'`
envelope, recognises the `{call, M, F, A, GL}` request shape,
and routes to the responder; the responder returns a result
matching OTP's documented contract in `erlang.erl:8348-8471`,
and `reply_gen_call` ships it back along the alias-pid-ref
path.

**Reachability caveat.** The responder is wired behind the
`'$gen_call'` to rex path *only*. On modern OTP (25+), the
ergonomic `rpc:call(OurNode, erlang, process_info, ...)`
delegates to `erpc:call` (`rpc.erl:492-493`), which uses
`spawn_request` rather than rex; that path does **not** reach
this responder. A peer that wants to invoke the responder
must either (a) issue a direct `gen_server:call` against rex
with a `{call, ...}` request as shown above, or (b) use
`rpc:block_call(OurNode, M, F, A)`, which sends the
`{block_call, M, F, A, GL}` request to rex via the same
`gen_server:call` path (`rpc.erl:531-535, 565-575`; rex's
`handle_call({block_call, ...}, ...)` clause at
`rpc.erl:201`). `dispatch_rex` recognises both `{call, ...}`
and `{block_call, ...}`; the peer-side semantic distinction
(spawn a worker vs. run synchronously on the rex gen_server's
loop) is invisible to us since we are the responder, not the
executor. Extending the responder to be reachable via
`spawn_request` so modern `rpc:call` / `erpc:call` clients see
the same values is a real chunk (see Open question 11),
deferred for the engineering reasons described there.

The shape contract:

- Unknown / dead pid (not in our process registry) -> reply
  with the atom `undefined`.
- Single-item form, supported key -> reply with
  `{Item, Value}`.
- Single-item form, unsupported key -> reply with the atom
  `undefined` (the documented behaviour for `process_info/2`
  on keys the runtime does not recognise for the target).
- List form, mixed keys -> the result list **includes only
  the supported keys** as `{Key, Value}` tuples; unsupported
  keys are *omitted* from the list (NOT `{Key, undefined}`).
  The exception is `registered_name`, which returns
  `{registered_name, []}` in the list form when the process
  has no registered name (the documented historical
  behaviour).

Per-key support matrix for hosted "processes" (pids allocated
via `Node::local_pid()` with active mailbox subscriptions):

- **Supported (return the documented value):**
  - `registered_name` -- looked up in the named-process
    registry; `[]` if not registered.
  - `links` -- list of linked pids (local + remote).
  - `monitors` -- our outbound monitors (`{process, Pid |
    {RegName, Node}}` tuples).
  - `monitored_by` -- list of pids whose monitor targets us.
  - `message_queue_len` -- the `Mailbox::len()` value at
    response time.
  - `status` -- always `waiting` for our mailbox
    subscriptions (we are not "running" in the Erlang sense;
    we are blocked in `Mailbox::recv`).
  - `trap_exit` -- mirrors the `Mailbox::trap_exit()`
    setting; defaults to `false`.
  - `group_leader` -- the group-leader pid recorded from
    the spawn request that created the pid, or the node's
    self pid if the pid was allocated locally without a
    spawn request.
  - `parent` -- `undefined` for locally-allocated pids;
    the spawning peer's pid for spawn-request-created pids.
  - `initial_call` -- `{erts_internal, dist_spawn_init, 1}`
    for spawn-request pids (matching OTP's wire fiction);
    `{undefined, undefined, 0}` for locally-allocated pids.
  - `current_function` -- `undefined` (we are not Erlang
    code).
- **Omitted (the responder leaves these out of the result
  list):**
  - `messages`, `dictionary`, `{dictionary, _}` -- we do
    not expose mailbox contents or process-dict equivalents.
  - `current_location`, `current_stacktrace`, `backtrace`
    -- we are not Erlang code; there is no meaningful
    location.
  - `heap_size`, `total_heap_size`, `stack_size`, `memory`,
    `garbage_collection`, `garbage_collection_info`,
    `min_heap_size`, `min_bin_vheap_size`, `max_heap_size`,
    `message_queue_data` -- no Erlang heap.
  - `reductions` -- no scheduler bookkeeping.
  - `priority`, `priority_messages` -- no scheduler.
  - `error_handler` -- no code dispatch.
  - `trace` -- no per-pid trace flags.
  - `async_dist` -- no per-pid dist signal queueing.
  - `catchlevel`, `last_calls`, `sequential_trace_token`,
    `suspending`, `binary`, `label` -- not modelled.

A peer asking for `process_info(OurPid, [registered_name,
links, message_queue_len, heap_size])` therefore gets
`[{registered_name, _}, {links, _}, {message_queue_len, _}]`
with the `heap_size` slot silently absent. This is the
OTP-documented shape; caller code on the peer that
gracefully tolerates absent keys (the way `observer` and
`recon` do) continues to work.

**Unsupported MFAs.** `erlang:process_info/2` is the only MFA
`dispatch_rex` answers; erly-node-blocking does not execute
arbitrary Erlang. For any other recognised `{call | block_call,
M, F, A, GL}` request, the responder replies
`{badrpc, {'EXIT', {undef, [{M, F, A, []}]}}}` -- the exact term
a real node returns when the function is not callable, so a peer
blocked in `rpc:call` fails fast instead of hanging until its
timeout (rex always replies, `rpc.erl:173-204`).

On a real node that term arises from a *genuine* failed `apply`:
the caught `undef` exception carries a stack that OTP trims to
exactly `[{M, F, A, []}]` (`erpc:trim_stack/4`,
`~/mirrors/github/erlang/otp/lib/kernel/src/erpc.erl:1322-1326`),
and `rpc:execute_call/3` wraps the caught exception into the
`{badrpc, {'EXIT', ...}}` envelope
(`.../rpc.erl:306-323`). erly runs no Erlang, so it *synthesises*
this term rather than catching a real exception -- but the
synthesis is **byte-faithful in shape** and **outcome-correct**.
`undef` is the standard, true signal that "M:F/A is not callable
on THIS node," which is literally the case for a partial /
heterogeneous node: a real node with the module unloaded returns
the identical term. The reply is therefore a **fabrication in
mechanism but faithful in outcome and shape**, not a value
invented to paper over a decode failure.

The residual gap is narrow and *diagnostic, not
wire-correctness*: a caller cannot distinguish "erly has not
implemented this MFA" from "this MFA is undefined everywhere."
Both are true statements that the function is not callable here;
only the *why* is blurred, and OTP itself offers no term that
draws that line. `undef` is in fact the **only good-citizen
answer** to an unmodified OTP `rpc:call` / `erpc:call` caller:
there is no OTP precedent for a distinct per-MFA "unimplemented"
signal, and a bespoke sentinel term would *break* callers that
match `{badrpc, {'EXIT', {undef, _}}}` to detect "not available
here." So the default is correct by construction, not a
placeholder awaiting a fix.

The path is also narrower than it first appears. On modern OTP
(23+), `rpc:call` / `erpc:call` route through `spawn_request`,
which lands on erly's **already-caller-owned** erpc host
(`erly-erpc-host-*` `handler_fn`), NOT the hardcoded
`dispatch_rex`. The synthesised `undef` fires only for
`rpc:block_call`, a direct `gen_server:call({rex, Node}, ...)`,
or legacy rex-era callers -- a narrow legacy path, not the
common case.

The open item is therefore a **consistency / completeness**
improvement, not a correctness fix: a **caller-supplied rex / RPC
handler hook** (analogous to the event-driven inbound
`SPAWN_REQUEST` seam per ADR 0035, and to the erpc / sys / global
hooks the crate already ships) that lets a caller answer
additional MFAs while `process_info` stays the built-in and
**`undef` stays the default** for anything the caller does not
handle. This is explicitly NOT a bespoke `unimplemented` sentinel
term -- that would break OTP callers. It is moderate priority:
the value is closing the last hole in the rex path's hook set so
it matches the other inbound seams, not repairing a wire-level
defect. The open design question is the API shape (sync reply vs
deferred reply, per-MFA dispatch vs catch-all); pre-1.0 the shape
is cheap to change.

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Async runtimes.** This crate is blocking by design. The
  tokio sibling `erly-node-tokio` lands in Wave 6 of the
  concurrency buildout (per `docs/process/concurrency-
  buildout-plan.md`) as a rewrite -- the blocking node's
  `Rc<RefCell<NodeCore>>` ownership model does not translate
  directly to a `Send`-bounded tokio task. ADR 0028
  formalises the strategy; ADR 0002 narrowed to permit tokio
  at the node tier and above.
- **Salsa.** ADR 0003. The node is operational, not a query
  cache.
- **Logging.** Foundation rule. The node emits typed
  `NodeEvent`s and typed errors; callers decide whether to
  log them.
- **Cluster orchestration.** Fanning queries across peers is
  `erly-cluster-fanout`'s job; rolling out releases is
  `erly-rollout`'s. The node is the substrate, not the
  orchestrator.
- **Authoring application-level processes that look real.**
  This crate is a *node*, not an application framework. There
  is no `gen_server`-shaped helper, no `supervisor`-shaped
  helper, no `application` lifecycle. The caller wires their
  own logic against the `Mailbox`, the `NodeEvent::SpawnRequest`
  event, and the `SystemMessageHandler` / `GlobalHandler` hooks;
  whether that logic looks like a
  gen_server, an actor system, or a flat dispatcher is the
  caller's choice.
- **DoS hardening against malicious peers.** Inherits the
  protocol-tier trust model: cookie-authenticated peers are
  trusted to follow the protocol. We bound frame sizes via the
  state machine's caps; we do not harden against attacker-tuned
  dist impersonators.
- **Process priority semantics.** OTP processes carry a
  `priority` (low / normal / high / max) honoured by the
  emulator's scheduler. erly-node-blocking's `Mailbox` is a flat
  FIFO with bounded depth; it has no scheduler, no
  priority. A caller that needs prioritised dispatch
  picks the order in which it drains different mailboxes
  itself. Out-of-domain because we are not the BEAM
  scheduler.
- **Application controller participation.** OTP's
  `application_controller` handles `application:start/1`,
  config queries, and cluster-wide application lifecycle.
  A Mode C erly-node-blocking could in principle answer
  `application_controller`-flavoured probes; we do not.
  Out-of-domain because erly-node-blocking is a node substrate, not
  an application framework -- the caller wires their own
  surface for these queries if needed.
- **Code-load instruction handling.** A peer can attempt
  `code:load_module/1` via RPC against our node. erly-node-blocking
  has no code path to load into; the RPC fails naturally
  (no `code` module on our side). Out-of-domain because we
  do not host Erlang bytecode; the companion library
  (`erly_companion`) is the correct surface for any
  code-load coordination on the peer side.
- **Tracer destination role.** A peer could call
  `erlang:trace/3` with a erly-node-blocking-side pid as tracer.
  Trace messages would arrive as ordinary sends to the
  mailbox; we deliver them transparently. Acting as a
  *richer* tracer (with `trace_pattern`, match-spec
  evaluation, etc.) is out-of-domain because we are not
  a BEAM trace caller; `erly-trace-blocking` is the home
  for trace-event consumption.

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **`pg` (process groups) participation.** *Tool-builder
  test:* a tool that wants to join a process group across
  the cluster. *Engineering reason:* `pg` is an application-
  level protocol with its own leader-election and state-
  machine, distinct from the wire-level `global` / `net_kernel`
  responders this crate hosts. The `erly-pg-host-{blocking,tokio}`
  crates are the right surface for a Rust node that wants to
  participate as a `pg` group member; routing it into the node's
  protocol-responder layer would misplace the abstraction.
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
  test:* a short-lived erly-node-blocking that wants the peer to
  assign its name (the way ephemeral observer nodes do).
  *Engineering reason:* dynamic names require an
  `unnamed@host`-style identity until the peer's handshake
  assigns a name, and the resulting name must be threaded
  through outbound encoding (every `Pid` / `Ref` we emit
  carries the assigned name once assigned). The
  initiator-side flag is set in `dist_util.erl`'s `send_name`
  path (the nameless caller sends host-only with
  `Creation = 0`, `dist_util.erl:439-447, 692-704`); the
  responder generates the assigned name via
  `net_kernel.erl:1705-1717` and returns `snamed:` status
  recognised in `recv_status` (`dist_util.erl:1041-1050`).
  Adds non-trivial state-machine complexity to the acceptor
  without an articulated workload at v0.1.
- **Inbound `DOP_ALIAS_SEND` / alias-targeted `DOP_ALTACT_SIG_SEND`.**
  *Tool-builder test:* a peer using `erlang:alias/1` to
  hand us a route that survives a monitor timeout. v0.1
  *emits* `DOP_ALIAS_SEND` outbound (via
  `SendTarget::AliasRef`, used internally by
  `reply_gen_call` for the `[alias | Mref]` reply path);
  the deferred piece is *receiving* on an alias addressed
  to us. *Engineering reason:* receive-side aliases
  require a parallel registry alongside the per-pid
  mailboxes plus an analogue of `erlang:alias/0,1` on the
  Rust side that lets a hosted process mint its own
  alias. Neither is in v0.1's process model. The
  asymmetric handling -- emit yes, decode no -- exists
  because reply-to-gen_call is the load-bearing flow at
  v0.1 and forces the emit path; nothing in v0.1 needs
  the decode path. `DOP_ALTACT_SIG_SEND` alias-targeted
  sub-cases share this deferral reason; Pid-targeted and
  Name-targeted sub-cases of op 37 are now handled (they
  do not require an alias registry).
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
  a caller surfaces a workload where a few large
  messages should trip the limit ahead of many small ones.

## Definition of done for v0.1

- The full public surface implemented per the *Public surface*
  section. No `unsafe`, no `panic!` on user input, no `unwrap`
  in non-test code.
- `Node::start` binds the listener, registers the node with
  EPMD via `erly-epmd-blocking`, and begins accepting inbound
  connections.
- Mode B and Mode C both functional:
  - Mode B advertises `DFLAG_PUBLISHED = 0`; handshake
    completes with real OTP peers; `nodes()` on a Mode B peer
    does *not* include us.
  - Mode C advertises `DFLAG_PUBLISHED = 1`; handshake
    completes; `nodes()` on a Mode C peer *does* include us;
    the peer's own `net_kernel` registers its view of our
    dist controller cleanly (intra-peer; no wire envelope).
- `NodeEvent::SpawnRequest` surfaces on inbound `SPAWN_REQUEST`
  and `SPAWN_REQUEST_TT`; the matching `SPAWN_REPLY` /
  `SPAWN_REPLY_TT` is sent when the caller calls
  `Node::reply_spawn_request` with `Accepted` / `Refused`.
  No caller reply => the request stays stashed and the peer's
  `spawn_request` / `erpc:call` hangs until its own timeout or
  the peer disconnects (matching OTP's unanswered-`spawn_request`
  behaviour); the stash entry is pruned on peer disconnect.
- `GlobalStrategy::HonestStub`: the `init_connect` ->
  `in_sync` flow works; the peer's `global_name_server` does
  not log errors over the connection lifetime.
- `Mailbox` subscription delivers inbound messages from real
  OTP peers to the registered local pid.
- `MailboxOverflowPolicy` mechanics implemented and unit-tested
  for all three variants:
  - `Unbounded`: enqueue path imposes no bound; matches OTP's
    `erl_message.c::queue_messages` semantics.
  - `Backpressure { high_water, low_water }`: multi-mailbox
    resume rule honoured (connection reads resume only when
    every backpressure-policy mailbox on the connection has
    drained below its own `low_water`).
    `MailboxBackpressureEngaged` / `MailboxBackpressureReleased`
    events emitted at the transition points.
  - `KillSubscription { max, reason }`: oversize triggers
    dead-letter; subsequent `Mailbox::try_recv` returns
    `Err(MailboxError::Killed { reason })`;
    `SubscriptionKilled` event emitted; linked / monitoring
    peer signal propagation wired through the standard
    link/monitor paths.
  Real-OTP stress validation (100k-message flood,
  `busy_dist_port` peer-side correlation, linked-peer signal
  delivery against a real OTP node) is deferred per Open
  question 15.
- `link` / `monitor` / `exit` flows work between local and
  remote pids. The matching `Mailbox` events (`Exit`,
  `MonitorDown`) fire. `trap_exit = true` mailboxes survive
  inbound EXIT signals and observe `MailboxEvent::Exit`
  instead of being dead-lettered; `trap_exit = false` (the
  default) mailboxes are dead-lettered on EXIT and propagate
  the reason outward to linked peers, matching the OTP
  `process_flag(trap_exit, _)` contract.
- Inbound RPC pattern: the peer's
  `gen_server:call({my_service, OurNode}, Request)` lands in
  the named pid's mailbox as a `'$gen_call'` envelope;
  `GenCallEnvelope::try_from_term` decodes the legacy Mref shape,
  the OTP-24+ `[alias | AliasRef]` shape, and
  `gen_server:multi_call/4`'s nested
  `[[alias | AliasRef] | MonitorRef]` tag. The reply path
  (`Node::reply_gen_call`) routes by `AliasRef` while echoing the complete tag.
  The alias-path round-trip is validated in two places: the
  `inbound_gen_server_multi_call_decode_and_reply` realotp test drives a
  real OTP `gen_server:multi_call/4` end-to-end; the unit test
  `reply_gen_call_emits_aliassend_for_inbound_call` verifies
  the outbound `AliasSend` carries the correct alias, complete tag, and reply
  term without an OTP peer.
- `process_info` responder: implementation responds to a
  peer's `process_info(OurPid, Item | ItemList)` per the
  *`process_info` responder semantics* section (supported
  keys return `{Key, Value}` in list form, bare in
  single-item form; unsupported keys are omitted from list
  form and return `undefined` from single-item form;
  unknown pid returns `undefined`; `registered_name` special
  case handled).
- `SystemMessageHandler`: when registered, a peer's
  `sys:get_state({my_service, OurNode})` reaches the
  handler and the handler's `Some(reply)` is dispatched
  through `Node::reply_gen_call`. With no handler registered,
  the call times out (drop-silent semantics, unit-tested).
- Real-OTP integration tests at
  `crates/erly-node-blocking/tests/realotp.rs`. Self-skip when
  `epmd` / `erl` are absent; otherwise run live by default
  (matching the erly-anchor / erly-cluster-fanout pattern).
  Spins up an `OtpFixture` node, starts a `erly-node-blocking` in Mode
  C, connects, verifies `nodes()` on the fixture returns the
  erly node, registers a name, sends a message back and
  forth, verifies the mailbox receives it, kills the fixture,
  verifies the mailbox observes `NodeDown`.
- Mode B equivalent test: verifies `nodes()` on the peer does
  *not* include the erly node when in Mode B; messaging via
  `RegSend` from the peer to our registered name still works.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green: `cargo build --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- `NodeError` variants reachable from the public API are
  exercised in unit + realotp tests: `InvalidConfig`
  (creation=0 rejection), `NameAlreadyRegistered` /
  `NameNotRegistered` (named registry round-trip),
  `PidNotLocal` (foreign-pid construction), `PeerNotConnected`
  (disconnect-absent path). Variants tied to live I/O failures
  (`BindFailed`, `ConnectFailed`, `HandshakeFailed`,
  `DispatchFailed`) are covered indirectly via the realotp
  suite's failure paths; explicit construction tests are not
  load-bearing pre-1.0 because the variants surface naturally
  from the I/O failure modes they wrap. `UnknownPid` is
  internal-only and not reachable from the public API.
- Scope-doc Status set to `ready (v0.1)` and the per-crate
  at-a-glance row in `02-roadmap.md` updated accordingly.

## Trust model

Per-crate-tier. The node trusts cookie-authenticated peers for
their protocol claims about identity and framing, the same
posture as `erly-erldist-blocking` one layer down. The
acceptor checks the cookie on every inbound handshake; bad
cookies surface as `InboundHandshakeFailed` and close the
inbound socket without a registry entry.

Inbound spawn handling is caller-driven. The caller decides
what to do with foreign code requests -- accept and run the
MFA, accept and synthesise a placeholder pid, refuse with any
atom reason. This crate validates the wire shape, surfaces the
parsed `SpawnRequest` as a `NodeEvent::SpawnRequest`, and
dispatches whatever `SpawnResponse` the caller hands back via
`reply_spawn_request`; what to do with it is policy, not
mechanism. A caller that replies `SpawnResponse::Accepted`
permissively on a node exposed on a hostile network is doing
something the trust model does not vouch for; the same applies
to peer-supplied messages and the caller-supplied `Mailbox`
caller.

Same-access caveat: the user attacking themselves (registering
hostile peers, accepting malicious spawn requests,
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
  Node-originated synthetic sender pids clone the process registry's
  canonical atom rather than parsing and interning the node name for
  each message. Remote-pid routing queries the peer registry with the
  pid's canonical node atom directly; it does not parse or allocate a
  `NodeName` per send, reply, link, monitor, or exit signal.
  Named-process teardown uses the registry's reverse index and is
  O(1); the registry enforces one name per pid.
  Link removal uses one occupied-entry lookup per endpoint and drops
  empty adjacency buckets through that same lookup.
  Monitor refs are reverse-indexed by source pid, so terminating a
  watcher visits only monitors that process created rather than
  scanning the full registry.
  Name-targeted monitors retain a ref-to-resolved-pid index, so
  demonitor updates only the affected target bucket.
  `process_info(Pid, registered_name)` uses the same O(1) reverse
  lookup rather than sorting the complete name table. Backpressure
  release checks temporarily take ownership of their paused-pid
  vector and filter it in place rather than cloning it per poll.
  Peer polling likewise filters its required sorted name snapshot
  in place rather than allocating a second vector.
  An idle `Mailbox::recv` parks on its slot's condition variable;
  enqueue and kill transitions wake it directly, with no sleep-poll
  loop or fixed latency floor. `Mailbox::recv_blocking` parks the
  same way with no deadline at all, so a caller awaiting an event
  with no grace window to enforce draws no CPU while it waits
  rather than re-arming a timer that re-checks nothing.
  Per-peer poll cost is `erly-erldist-blocking::poll`'s cost
  (a single socket read per peer per `poll` slice).
- **"Don't be embarrassing."** The node is not in any hot
  loop today.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a caller workload where the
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

Callers wanting threaded multi-mailbox dispatch wrap the
`Node` behind their own threading model -- a typical shape is
one thread owning the `Node` and driving `poll`, and per-pid
worker threads holding `Mailbox` handles that the owner thread
hands them at `subscribe` time. The `Mailbox` itself is `Send`
(the underlying queue uses a `Mutex` internally so the
draining side can run on a different thread from the side that
fills it during `poll`).

The node spawns no threads internally. No async runtime in
this crate; the tokio sibling `erly-node-tokio` lives apart.
No salsa. The node emits `tracing` events at lifecycle
transitions per ADR 0028 (pool tier and above may log; this
crate is layer 7 and adopts `tracing` from the start). No
`mio`.

## Test strategy

- **Unit tests.** `NodeConfig` validation (creation == 0 ->
  `InvalidConfig`); identity allocation (monotonic Pid +
  Reference); peer registry add / remove; named-process map
  insert / collision / unregister / whereis; mailbox enqueue /
  drain under each `MailboxOverflowPolicy` variant.
- **Mock-driven tests.** Net_kernel responder dispatches each
  understood request shape; global stub returns `in_sync` on
  `init_connect`; an inbound `SPAWN_REQUEST` / `SPAWN_REQUEST_TT`
  surfaces a `NodeEvent::SpawnRequest` carrying the parsed
  `SpawnRequest`, and `reply_spawn_request` dispatches the
  matching `SPAWN_REPLY`; an unanswered request is pruned on peer
  disconnect. Mocks use `erly_otp_harness::mock::MockAdapter` per
  the shared test-mock pattern.
- **Real-OTP integration tests (live by default).** Full
  handshake in both directions (inbound + outbound); Mode B
  vs Mode C visibility against an `OtpFixture`;
  `SPAWN_REQUEST` round trip from peer to node;
  `global` `init_connect` handshake completes without the
  peer logging errors; link semantics across nodes (link
  established, peer dies, our mailbox observes
  `MailboxEvent::Exit`); monitor across nodes (monitor
  established, peer-pid dies, our mailbox observes
  `MailboxEvent::MonitorDown`).

  **Connection-inversion pattern for inbound-from-OTP tests.**
  Existing `OtpFixture` realotp tests use the Rust-side as the
  dialer (Rust opens the dist connection to OTP). For
  `erly-node-blocking`'s inbound surface the dialer is OTP. The pattern
  composes existing harness primitives without requiring new
  API:
  1. Start `OtpFixture` with the default benign `-eval`.
  2. Start `Node` configured with `epmd_port =
     fixture.epmd_port()` and `cookie = fixture.cookie()` so
     the two share the EPMD instance.
  3. `Node` binds its TCP listener and registers its short name
     with EPMD; from this point any peer that asks EPMD for the
     short name gets our port.
  4. The test opens an ephemeral Rust-to-OTP RPC connection
     (e.g. `AppRuntimeClient::connect` or a direct `rpc::Rpc`)
     and calls `net_kernel:connect_node('erly@127.0.0.1')` on
     the OTP node.
  5. The OTP node's `net_kernel` looks up our short name in
     EPMD, dials our listener; `Node`'s acceptor emits
     `NodeEvent::PeerConnected { direction: Inbound, .. }`.
  6. Test asserts via `Node::poll` that the event arrived.

  The harness exposes everything this needs today
  (`epmd_port()`, `cookie()`, the RPC primitives). A future
  `OtpFixture::trigger_connect_to(node_name)` sugar helper
  earns its place at the second or third inbound test;
  premature at v0.1.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracles live one layer down in
  `erly-erldist`. The integration tests are the live
  differential for this crate's lifecycle and dispatch
  contracts.

## Open questions

These are deferred design decisions, each with a concrete
trigger for revisiting.

1. **Full global participation.** Deferred. The five-phase
   protocol (`init_connect`, `init_connect_ack`, distributed
   lock on `?GLOBAL_LOCK`, `exchange` + per-conflict
   resolver, `in_sync`; see `lib/kernel/src/global.erl`
   lines 937-953, 1163-1324) plus a per-peer locker process
   (`global.erl:144`) plus transitive `sync_others` pinging
   (`global.erl:1940`) adds substantial machinery -- a
   distributed name table, a distributed lock manager,
   conflict-resolver dispatch, and outbound connect to
   nodes the caller never named. A future sibling crate
   (hypothetically `erly-node-global-full` -- it does not
   exist today) would implement these behind a new
   `GlobalStrategy::FullParticipant` variant; erly-node-blocking
   core stays unchanged, and the `HonestStub` / `Refuse` /
   `Custom` strategies keep covering the stub-participation
   surface this crate owns. Full participation is a
   substantially different abstraction, so it lands in a
   sibling, not in erly-node-blocking core. Trigger: a caller
   surfaces who needs `global:register_name` resolution across
   a partition that includes our node.

2. **Push subscription for `NodeEvent` stream.** Today
   `NodeEvent`s drain through `poll`; a caller that wants
   a callback-shaped or channel-shaped event source builds
   it on top. Trigger: a caller surfaces a use case where
   the poll model is awkward (typical candidate: a
   long-running observability agent that wants events in a
   background thread).

3. **Multiple `Node` instances in one process.** Each
   `Node` owns its own `TcpListener` and its own EPMD
   `ALIVE2_REQ` registration; EPMD keys solely on `symname`
   (`erts/epmd/src/epmd_srv.c:1407-1412`), so distinct node
   names register independently. The handshake carries
   `this_node` per-connection (`dist_util.erl:318`); peers
   see two unrelated nodes that happen to share an IP and
   apply no host-level uniqueness check. Not in v0.1's
   exercised shape; verify if a caller surfaces (typical
   candidate: a fan-out forensic tool running one
   erly-node-blocking per analysed cluster from a single OS
   process).

4. **Exposing the dist controller handle for diagnostics.**
   OTP's controller is a `port() | pid()`
   (`erts/preloaded/src/erlang.erl:6073-6089`);
   `inet_tcp_dist` uses the TCP port
   (`inet_tcp_dist.erl:123` + `dist_util.erl:573-588`),
   which is not addressable from the peer side -- a peer
   cannot `process_info(Port, ...)` on a remote port and
   `monitor(process, Port)` only works on local ports. Our
   synthesised controller similarly has no peer-side
   analog; a `Node::dist_controller_handle(peer)` accessor
   would only be an our-side introspection aid. Trigger: a
   caller surfaces who needs to correlate connection-
   lifecycle events against an internal handle (typical:
   a forensic probe logging per-connection state).

5. **Simultaneous outbound + inbound connect tiebreak.**
   Implemented. OTP's tiebreak is lexicographic on
   node-name atom (`net_kernel.erl:1500-1542`): on the
   receiver of an `accept_pending` request with an
   existing pending connection, line 1511's `MyNode >
   Node` rejects the inbound with `nok_pending`
   (translated to wire `nok` by `dist_util.erl:341`);
   otherwise the inbound displaces the existing pending
   owner (`net_kernel.erl:1525`, `exit(OldOwner,
   remarked)`) and replies `ok_pending`, which
   `dist_util.erl:336` translates to wire
   `ok_simultaneous`. The outbound `recv_status` path
   (`dist_util.erl:1080`) treats `ok_simultaneous` like
   `ok` and continues the handshake; our outbound
   initiator already matches that behaviour
   (`erly-erldist::handshake.rs` handle_status arm).
   Erly-node tracks pending outbounds in an
   `Arc<Mutex<HashSet<NodeName>>>` populated by
   `Node::connect` / `connect_at_addr` and consulted by
   the listener's accept predicate; the predicate emits
   `AcceptDecision::Refuse` (wire `nok`) when
   `my_name > peer` and `AllowSimultaneous` (wire
   `ok_simultaneous`) otherwise. Single-threaded blocking
   semantics mean the racing-inbound scenario rarely
   materialises within a single `connect()` call from
   our side, but the wire decision is now correct
   whenever the listener sees an inbound for a pending
   peer (e.g. from a multi-threaded caller driving
   `connect` and `poll` concurrently, or via the
   `_test_mark_outbound_pending` doc-hidden seam used by
   the tiebreak unit tests).

   **TLS listener predicate path.** The `set_accept_predicate`
   hook on a `NodeListener::Tls` variant is a no-op: the TLS
   accept path in `erly-erldist-tls-blocking` has no
   pre-handshake predicate surface, so the predicate is
   silently dropped. The only erly-node-blocking caller of
   `set_accept_predicate` is the simultaneous-connect tiebreak
   above, and it IS applied to TLS -- post-accept, in
   `accept_pending`: when an outbound handshake is in flight to
   the inbound peer and our name is lexicographically greater,
   the just-accepted TLS connection is dropped and
   `InboundHandshakeFailed` is surfaced (the `nok_pending`
   outcome); the `my_name <= peer` case falls through to the
   displace-and-insert path (`ok_pending`). The remaining gap is
   only performance: for a TLS connection that the tiebreak will
   refuse, the full TLS handshake (cert verification, key
   exchange) completes before `accept_pending` drops it. OTP
   sidesteps this by applying its tiebreak pre-handshake
   (`net_kernel.erl:1500-1542` calls the handshake predicate
   before `dist_util:handshake_other_started` completes the
   exchange). Lifting the performance gap requires restructuring
   the TLS accept path to expose a pre-handshake predicate hook
   analogous to the TCP path. Trigger: a caller encounters
   measurable handshake overhead from rejected
   simultaneous-connect attempts over TLS.

6. **Creation collision on restart.** EPMD assigns
   creation per `ALIVE2_REQ`: `epmd_srv.c:738-746` returns
   `cr_counter`, monotonically bumped on slot reuse
   (`bump_creation`, lines 733-736, floor 4); new slots
   seed from `current_time(g)` (line 1475). Stale peer refs
   encoded with a previous creation are silently rejected
   by `erts_pid_ref_lookup` (returns `am_undefined`); send
   and monitor operations drop without observable error on
   either side. Collision requires EPMD restart plus
   same-second registration plus a peer holding a stale
   ref -- pathological without operator intent. Trigger
   for revisiting: a caller surfaces who restarts a
   erly-node-blocking frequently enough that the silent-drop shape
   becomes a measurable nuisance.

7. **Dynamic node names (`DFLAG_NAME_ME`).** Initiator-only
   feature. A nameless node sends just its host
   (`dist_util.erl:439-447, 692-704`, `send_name` with
   `Creation = 0`); the named peer generates
   `<rand36>@host` plus a fresh creation
   (`net_kernel.erl:1705-1717`) and replies with wire
   status `snamed:` (`dist_util.erl:1041-1050`). The use
   case is ephemeral clients (escript, `erl -name
   undefined`); erly-node-blocking is the *peer-side* surface
   where stable identity is the point. A NAME_ME variant
   would belong in the client-only path
   (`erly-erldist-blocking::connect`), not in erly-node-blocking.
   Trigger: a caller surfaces who wants client-only
   NAME_ME *and* finds the existing
   `erly-erldist-blocking` surface insufficient -- in
   which case the work lands there, not here.

8. **General-purpose `DOP_ALIAS_SEND` routing.** Inbound
   `DOP_ALIAS_SEND` (op 33) is already handled for the
   RPC-reply carrier path (`is_rpc_reply` routes it to the
   hosted client's `Rpc`). What remains deferred is
   general-purpose alias routing: delivering inbound alias
   messages to arbitrary local pids that minted a ref via
   `erlang:alias/0,1`. erly-node-blocking's process model does not
   yet mint outbound aliases (`gen.erl:252-265` is the
   canonical caller-side mint), so no such inbound carrier
   arises in the exercised shape. Trigger: a caller
   surfaces who needs to mint outbound aliases from
   erly-node-blocking processes for use as reply-to targets.

9. **Companion-mediated outbound monitoring.**
   `net_kernel:monitor_nodes`
   (`lib/kernel/src/net_kernel.erl:468-511`) is per-local-
   process via `process_flag(monitor_nodes, true)`; OTP has
   no primitive that publishes `nodes()` to a remote pid,
   and every in-tree caller
   (`net_adm:world` at `lib/kernel/src/net_adm.erl:198-224`)
   composes locally. A Mode-B erly-node-blocking that wants
   peer-side nodes-view deploys a ~5-line companion
   process (`spawn` + `monitor_nodes(true)` + forward-to-
   erly-mailbox loop) via the `erly_companion` library.
   v0.1 leaves this as a caller composition; trigger to
   absorb into erly-node-blocking is a caller who would build
   the same shape more than once or wants the companion
   lifecycle managed atomically with the erly-node-blocking
   lifecycle.

10. **`MailboxOverflowPolicy` stress validation.** The
    chunk-3 unit tests cover the policy mechanics
    (Unbounded enqueue, Backpressure engaged/released
    multi-mailbox semantics, KillSubscription dead-letter
    + EXIT/DOWN propagation). The DoD bullet originally
    claimed end-to-end stress validation (100k message
    flood under Unbounded; `busy_dist_port` observation
    against a peer-side correlation under Backpressure;
    linked-peer signal delivery on KillSubscription under
    a real OTP node). The stress paths shipped without
    that real-OTP validation; the mechanics being correct
    is the v0.1 bar. Trigger: a caller surfaces a
    production workload that exercises the overflow
    policies and would benefit from the validated
    behaviour against a real BEAM peer. Add a focused
    realotp test in `erly-node-blocking/tests/realotp.rs` then.

11. **`process_info` responder reachable via
    `spawn_request`.** Today the responder is wired behind
    the `'$gen_call'` to rex path (`dispatch_rex`); modern
    OTP `rpc:call` / `erpc:call` route through
    `spawn_request` and never reach it. **The framing in
    earlier drafts of this entry was wrong about the wire
    mechanism.** `erpc:call` uses `[{reply, error_only},
    monitor]` (`lib/kernel/src/erpc.erl:297-323`) and reads
    the value out of the monitor `'DOWN'` reason, not a
    value-bearing `spawn_reply`. `erpc:execute_call`
    (`erpc.erl:1260-1277`) wraps the result as
    `{Ref, return, Value}` (or `{Ref, throw|exit|error,
    Reason[, Stack]}`) where `Ref` is the *caller-supplied*
    ref carried in the args list (`erpc.erl:304-305`), and
    exits with that tuple as its reason; `result(down,
    ...)` (`erpc.erl:1373-1380`) unwraps the DOWN reason.
    Closing the gap therefore requires: (a) recognising
    `erpc:execute_call`-shaped spawn_requests, (b)
    synthesising a short-lived local pid, (c) replying
    `SPAWN_REPLY` success (op 31) to satisfy the monitor
    request, then (d) emitting a `MONITOR_P_EXIT` signal
    (op 21) from that synthesised pid with reason
    `{CallerRef, return, build_process_info_reply(...)}`.
    The hook crosses into the monitor / link signal layer;
    it is heavier than a small wire-recognizer. Generalises
    to other commonly-rpc-called BIFs (`erlang:whereis`,
    `erlang:registered`, `erlang:system_info`, etc.) once
    the recogniser table exists. *Engineering reason for
    deferral:* steps (b)-(d) above cross into the
    monitor / link signal layer: the synthesised pid must be
    allocated, its monitor-by entry must be recorded (so the
    `MONITOR_P_EXIT` we emit is OTP-faithful), and the exit
    signal fan-out must fire correctly when the synthesised pid
    is dropped. That is the same lifecycle machinery the
    accepted-spawn path exercises; reusing it for an
    erpc-responder table requires threading the synthesised-pid
    lifecycle through `dispatch_spawn_request` rather than
    through the caller's `reply_spawn_request` path, which
    is a non-trivial internal refactor. Additionally, a proper
    erpc-recogniser table (one entry per handleable BIF) needs
    a design pass so the recognition logic stays O(1) and the
    table is extensible without touching the dispatch core.
    *Trigger:* the erpc responder work becomes justified when
    a realotp test confirms that modern `rpc:call` / `erpc:call`
    from an OTP peer cannot reach the `process_info` responder
    at all, and a caller's deployment requires those callers
    to get real answers rather than the `rpc:block_call` fallback.
    The `gen_server:call` against rex path (and `rpc:block_call`,
    see *`process_info` responder semantics* above) remain the
    supported deliberate path until then.

12. **`#[doc(hidden)] pub` test-seam policy.** Seven seams
    exist in the v0.1 surface:
    1. `pub mod identity` (re-exports `ProcessRegistry`).
    2. `pub mod names` (re-exports `NamedProcessRegistry`).
    3. `ProcessRegistry::set_next_id_for_test`.
    4. `Node::start_no_epmd` (binds without EPMD
       registration).
    5. `Node::connect_at_addr` (outbound dial bypassing the
       EPMD lookup).
    6. `Node::_test_mark_outbound_pending` (Q5 -- seeds the
       pending-outbound set for tiebreak tests).
    7. `Node::_test_clear_outbound_pending` (Q5 -- companion
       to the above).

    Each is genuinely test-only (the modules expose internal
    registry types for unit tests that don't go through
    Node; the `start_no_epmd` / `connect_at_addr` pair lets
    tests bind / connect without EPMD; the `_test_*` pair
    lets tests deterministically exercise listener-side
    handshake decisions that depend on outbound-pending
    state). The `#[doc(hidden)] pub` pattern is conventional
    for test-only-but-exposed APIs but accumulates pre-1.0.
    Trigger for revisiting: the 1.0 readiness sweep moves
    these behind a `test-helpers` cargo feature (gated
    dev-dep enable). Until then the seams stay as-is; their
    existence is documented here so the 1.0 sweep does not
    surprise. The count grows when a new test exercises a
    handshake / registry path that production callers
    cannot reach via the public surface; update this entry
    when it does.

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
  Splitting into `erly-node-hidden` and `erly-node-visible`
  would create artificial seams and force callers who want
  both modes (a fan-out tool that talks to some clusters as
  hidden and others as visible) to instantiate two different
  types. The configuration shape is the right cut here.
- **Single-crate lifecycle pattern (no codec / blocking split).**
  Per ADR 0017, the split applies to live-node BIF-query
  wrappers where the codec is the value-add. This crate's
  value-add is the lifecycle contract -- the listener, the
  acceptor, the peer registry, the dispatch loop. Splitting
  into a `erly-node` codec + `erly-node-blocking` adapter would
  be ceremony: the codec would have nothing meaningful to do
  (the wire shapes are owned by `erly-erldist` two layers
  down). Matches the `erly-anchor`, `erly-trace-blocking`,
  `erly-msacc-blocking` lifecycle-crate shape.
- **Inbound `SPAWN_REQUEST` is an event, not an installed
  handler (ADR 0035).** Every inbound request auto-defers: the
  node stashes a reply slot keyed by `request.ref_` and surfaces
  `NodeEvent::SpawnRequest`; the caller decides accept / refuse
  / dispatch and replies via `Node::reply_spawn_request`. Foreign
  code execution is the caller's policy decision, not ours. A
  node that wants to be a real peer for a cooperating cluster
  replies `Accepted`; a node that wants to be visible but inert (a
  forensic probe, an observability agent that should not run
  peer-supplied code) replies `Refused` (the named convenience
  `SpawnResponse::refused_system_limit()` is `system_limit`, the
  OTP-canonical atom emitted on the same wire path at
  `dist.c:3003` when the runtime cannot spawn -- "we hit a
  self-imposed limit" is the closest honest framing for a
  caller-driven refusal). `noproc` is **not** an OTP
  SPAWN_REPLY atom and is deliberately not used here. The event
  model replaced the former synchronous `SpawnHandler` install
  (the only real caller, `erly-erpc-host-blocking`, drives the
  event loop) so the inbound sub-protocol can cross the
  `NodeSubstrate` seam (ADR 0034) and serve a BYO-runtime
  substrate from one host implementation. Consequence: a Node
  with no spawn-handling caller no longer auto-refuses -- it
  stashes and surfaces the event, and an unanswered request leaves
  the peer's `spawn_request` pending (OTP-faithful) until the peer
  disconnects, when the stash entry is pruned. Callers wanting
  bounded waiting can set `NodeConfig::spawn_defer_timeout`.
- **`GlobalStrategy::HonestStub` default.** Claims zero names,
  the peer's `global_name_server` does not log errors over
  the connection lifetime, but we do not pretend to
  participate fully. `Refuse` is offered for Mode B's spirit
  (no protocol response, peer times out and treats us as a
  non-participant); `Custom` is offered for the rare caller
  that wants to inject domain-specific behaviour. The default
  picks the option that *looks* most like a real-but-empty
  node from the peer's perspective.
- **`HonestStub` skips `init_connect_ack`.** Verified safe
  against OTP 28. `global.erl:1597-1612` treats
  `init_connect_ack` as informational -- tag check on receive,
  restart on mismatch, with no "ack-received" bit recorded in
  state; `handle_cast({in_sync, ...})` at
  `global.erl:1293-1308` references no prior ack. The
  comment block at `global.erl:924-931` is explicit:
  "The init_connect_ack messages are only there to confirm"
  alignment; lockers begin work as soon as `init_connect` is
  exchanged. Sending `in_sync` immediately is wire-correct
  against every OTP version that ships `global.erl`. A
  hypothetical non-OTP global-protocol implementation could
  gate `in_sync` on a prior ack; if one ever surfaces,
  `HonestStub` grows an "echo the ack then send `in_sync`"
  variant. Not Open-Q-tracked; the unblock condition is too
  hypothetical.
- **Poll-driven, no internal threads.** Matches the rest of
  the blocking foundation. A thread-per-peer shape inside the
  node would force a threading choice on every caller plus
  shutdown / panic-handling complexity that does not earn its
  keep at this layer. Callers that want a thread wrap the
  poll loop themselves.
- **`#[doc(hidden)] pub` test seams in v0.1.** Seven seams
  ride on the v0.1 surface: `Node::start_no_epmd` (binds
  without registering with EPMD; mirrors the
  `erly-erldist-blocking::bind_without_epmd` pattern),
  `Node::connect_at_addr` (outbound dial bypassing the EPMD
  lookup; mirrors `connect_at`), `pub mod identity` and
  `pub mod names` (expose `ProcessRegistry` /
  `NamedProcessRegistry` for unit tests that exercise
  registry mechanics directly), the internal
  `ProcessRegistry::set_next_id_for_test` counter-winding
  helper, and the
  `Node::_test_mark_outbound_pending` /
  `Node::_test_clear_outbound_pending` pair (Q5 -- seeds
  the pending-outbound set for the simultaneous-connect
  tiebreak tests, which cannot otherwise drive the listener
  predicate deterministically). Each is genuinely test-only;
  the `#[doc(hidden)]` marker keeps them out of generated
  docs but they ride the public crate surface. The 1.0
  readiness sweep moves them behind a `test-helpers` cargo
  feature (gated dev-dep enable in consuming test crates);
  until then the pattern matches sibling crates and Pre-1.0
  discipline allows it. Open question 12 carries the
  trigger.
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
  - **Backpressure resume rule is "all mailboxes below
    `low_water`."** When two or more mailboxes on the same
    peer connection are subscribed under a `Backpressure`
    policy, the connection is paused as soon as *any* of
    them crosses its `high_water` and stays paused until
    *every* `Backpressure`-policy mailbox on that connection
    has drained below its own `low_water`. The alternative
    "resume when *any* mailbox is below `low_water`" was
    rejected because it risks cycling: a still-saturated
    second mailbox keeps re-tripping `high_water` the moment
    reads resume, repeatedly bouncing the connection in and
    out of backpressure. The alternative "resume when the
    mean / median of mailbox depths is below `low_water`"
    was rejected because the resume condition becomes opaque
    to the operator (an inbound flood pattern that targets
    one mailbox could look fine on average while that one
    mailbox is buried). The all-below-`low_water` rule is
    simpler, preserves the no-message-lost guarantee, and
    makes the "which mailbox is holding up the connection"
    diagnosis trivial. The cost -- a slow mailbox holds up
    faster ones sharing the same peer connection -- is the
    same cost the "Per-pid fairness in `Backpressure` mode"
    deferred entry covers; the engineering reason there
    applies here too.
- **`LocalNodeIdentity` not introduced in `erly-symbols`.**
  Existing `erly_symbols::Pid::new` and
  `erly_symbols::Ref::new` accept the fields we need
  (node, creation, ids). A separate "local identity" type
  would be ceremony, not separation of concerns. ADR 0004's
  consolidation discipline argues against forks of identity
  types; we follow the existing constructors.
- **TLS transport via internal enum, not generics.** The
  connection-type variation lives in an internal `PeerConn` enum
  (`Plain(Box<DistConnection>)` / `Tls(Box<TlsDistConnection>)`)
  that implements `Adapter` and forwards the methods the node
  calls on a peer connection. A generic `Node<A: Adapter>` would
  have rippled the type parameter through `Node`, `NodePeerHandle`,
  and every `Node::start_*` constructor. The enum keeps the public
  surface non-generic at the cost of one surface change
  (`NodePeerHandle`'s `Adapter::Error` is the typed `PeerConnError`
  rather than `DistBlockingError`). The node is homogeneous
  (OTP `proto_dist` is node-wide), so the enum cannot produce mixed
  peers by construction. `TlsListener::bind` is no-EPMD, so
  `Node::start` performs EPMD registration node-side via
  `erly_epmd_blocking::register`.

## Notes on shape

The public API is designed against the OTP source as the
canonical reference. The lifecycle (bind, register, accept,
handshake, dispatch, drop) mirrors `dist_util.erl`'s
`do_setup` / `do_accept` plus the `con_loop` driver, lifted up
from a per-connection scope to a per-node scope. The `Mailbox`
shape is the caller-side equivalent of an OTP process's
mailbox; the `Node::send` shape is the caller-side equivalent
of the `Pid ! Message` send.

The `SystemMessageHandler` and `GlobalHandler` traits, and the
event-driven inbound `SPAWN_REQUEST` seam (`NodeEvent::SpawnRequest`
+ `Node::reply_spawn_request`, ADR 0035), are this crate's own
choices; the `NodeMode`, `GlobalStrategy`, and
`NetKernelStrategy` enums are this crate's framing of the OTP
peer's expectations. The wire-format claims (the five global
phases, the SPAWN_REQUEST / SPAWN_REPLY opcode set, the
DFLAG_PUBLISHED bit) all come from the OTP sources verbatim.

The existing acceptor flow lives in `erly-erldist-blocking`
(per the foundation buildout amendment to that crate); this
crate consumes it. The companion-library scope doc
(`docs/crates/erly-companion-beams.md`) is the sibling artifact
that some callers will deploy onto the peers this node talks
to (for `erly-anchor`-style cleanup-on-disconnect work);
`erly-node-blocking` itself does not require it. Callers wanting
peer-side coordination beyond what dist signals can express
(ETS introspection, peer-side `monitor_nodes` forwarding, the
broader hook surface) can deploy the companion alongside the
erly-node-blocking deployment; the integration is loose -- the
companion exposes a typed RPC surface and erly-node-blocking makes
ordinary RPC calls through its outbound peer connections.

## Hosting a service: handling inbound RPC

The canonical pattern for a long-running Rust-side service
that wants to *be reachable as a BEAM-cluster peer*. A peer
calls `gen_server:call({my_service, OurNode}, Request)` (or
`erpc:call(OurNode, my_module, my_func, Args)`); erly-node-blocking's
job is to make the call observe the same wire contract any
other BEAM node provides, so peer code does not have to
special-case us. The end-to-end flow:

1. Caller allocates a local pid:
   `let pid = node.local_pid();`
2. Caller subscribes to the pid's mailbox, choosing whether
   they want to trap exits:
   `let mut mailbox = node.subscribe_with_options(pid,
   MailboxOptions { policy: ..., trap_exit: true })
   .expect("local pid")`.
3. Caller registers a name for the pid so peer code can
   address us by atom:
   `node.register_name(atom("my_service"), pid)?;`
4. Peer-side application code does
   `gen_server:call({my_service, 'erly@host'}, Request)`. On
   the wire this becomes a `DOP_REG_SEND` envelope with `To =
   my_service` (atom), `Msg = {'$gen_call', {FromPid, Tag},
   Request}`. The `Tag` shape is `[alias | Mref]` (remote
   path) per `gen.erl:231-281`.
5. erly-node-blocking routes the message to `pid`'s mailbox; the
   caller's `mailbox.recv()` returns
   `MailboxEvent::Message(term)` where `term` is the
   `'$gen_call'` envelope.
6. Caller parses the envelope:
   `let envelope = GenCallEnvelope::try_from_term(&term)
   .expect("gen_call shape");`
7. Caller dispatches the request, produces a reply term,
   and replies:
   `node.reply_gen_call(&envelope, reply_term)?;`
   For the remote path (`GenCallTag::Alias`), erly-node-blocking
   encodes the reply as `DOP_ALIAS_SEND` (op 33) addressed
   to the nested alias reference and echoes the complete received tag in
   `{Tag, Reply}`. Retaining the complete tag is required by
   `gen_server:multi_call/4`, whose tag also carries a monitor reference.

The pattern composes with `trap_exit` for clean shutdown:
when the calling peer dies, the alias-creating monitor fires
on the peer side and the caller-pid's mailbox eventually
gets the DOWN signal; we observe it as
`MailboxEvent::MonitorDown` if we monitored the caller in
advance. For `link`-based supervision relationships (peer
calls `link(OurPid)` on the gen_server pid), `trap_exit =
true` lets the service degrade gracefully on peer
disconnect: it gets `MailboxEvent::Exit { from, reason:
noconnection }` and can clean up state instead of being
killed.

For `sys`-protocol participation (a peer calls
`sys:get_state({my_service, OurNode})` or
`sys:get_status(...)`), register a `SystemMessageHandler` in
`NodeConfig`. The wire shape is `{system, From, Request}`
delivered to whichever pid is registered; erly-node-blocking
recognises the system-message envelope and dispatches to the
handler rather than enqueuing the raw message. The handler
returns `Some(reply)` to reply (erly-node-blocking handles the
`gen:call` reply mechanics) or `None` to drop (peer's `sys:`
call times out).

## Group leader handling

`SpawnRequest.group_leader: Pid` is passed through to the
caller (on the `NodeEvent::SpawnRequest`) verbatim. The peer
set it on the wire as a dedicated control-tuple field (per
`dist.c:2884-3009`'s `gl` field validation, accepting both
local-to-peer and external pids); the value identifies "the
process that should receive IO from this spawn target."

erly-node-blocking itself emits no IO from Rust code, so the
group-leader pid is *advisory* by default -- we store it
against the spawned pid's metadata and surface it through
the `process_info(_, group_leader)` responder, but we do not
auto-route anything to it.

Caller patterns that benefit from the value:

- A service that wraps a Rust function exposing logical
  "stdout" through BEAM tooling. Send formatted output to
  the group-leader pid via
  `Node::send(SendTarget::RemotePid(group_leader),
  io_message)` using the `io_protocol`-style request shape
  (e.g. `{io_request, From, ReplyAs, {put_chars, unicode,
  Chars}}`). The peer's group leader processes the request
  and routes to the cluster-wide IO destination.
- A service that wants to honour peer-side trace / log
  routing. Forward log entries to the group leader the same
  way OTP applications do.

For locally-allocated pids (not created by a spawn request),
the group leader defaults to the node's own self-pid. This
mirrors `erlang:spawn/1`'s default of inheriting the caller's
group leader; erly-node-blocking has no "caller" so the substitute is
the node itself.

## Composing with the rest of the stack

erly-node-blocking is specifically the surface for *being* a BEAM
cluster peer -- accepting inbound dist connections, hosting
named processes, responding to peer protocols, and showing
up (Mode C) or not (Mode B) in the peer's `nodes()`. It is
not required for the more common case of a Rust client that
*calls into* a BEAM cluster.

The line is "do you need to accept inbound dist
connections?":

- **Mode A (client only).** A Rust process that only needs to
  call BEAM nodes via RPC, send messages to peers, observe
  trace events from a peer-side tracer, or interrogate a
  cluster's state composes the rest of the erly stack
  without `erly-node-blocking`. The typical shape:
  `erly-erldist-blocking::connect(peer, ...)` for one-shot
  client work, `erly-dist-pool-blocking` for managed outbound peer
  pools, `erly-anchor` for cleanup-on-disconnect coordination,
  `erly-rpc` for typed RPC envelopes, `erly-cluster` and
  the live-node BIF wrappers (`erly-process-info-blocking`,
  `erly-supervisor-blocking`, etc.) for blocking queries against the
  cluster. None of these reach for `erly-node-blocking`.
- **Mode B / Mode C.** A Rust service that needs to *receive*
  unsolicited messages from peers (because a peer-side
  process holds a pid we gave them and sends to it), host
  named processes peers can address by atom, expose a
  gen-server-shaped surface, or participate in `nodes()`
  visibility uses `erly-node-blocking`. The crate composes with the
  rest of the stack: `connect` returns a
  `DistConnection` that the caller can drive through
  `erly-rpc` exactly as if it had come from the Mode A
  path.

The choice is not exclusive: a Mode B node holding a single
inbound listener can still use `erly-rpc` for outbound RPC
through its own peer connections. The point of the
distinction is to make clear that `erly-node-blocking` is the right
reach when *being* a peer matters, not when *talking to* a
peer is enough.

## Cross-doc reference: erly_companion

The peer-side library at `docs/crates/erly-companion-beams.md`
is intentionally not a dependency: a erly-node-blocking operating
without the companion is a complete, supported deployment
shape. The companion earns its place when the caller wants
something the dist wire cannot express -- chiefly
cleanup-on-disconnect (the erly-anchor flow) and peer-local
helpers (ETS iteration, future code-load coordination). Both
docs evolve independently within their own scope; the
boundary between them is the wire (dist messages,
cookie-authenticated, defined by the protocol crates).

## Cross-references

- ADR 0028 -- async runtime strategy. The tokio sibling
  `erly-node-tokio` lands in Wave 6.
- ADR 0031 -- host crates. Cluster-member orchestration
  controllers compose this crate with `erly-genserver-
  blocking`, `erly-supervisor-host-blocking`, etc.
- ADR 0032 -- naming convention. This crate is the renamed
  `erly-node`; the tokio sibling carries the `-tokio`
  suffix.
- `docs/design/06-concurrency-direction.md` -- master strategy.
- `docs/design/08-cluster-member-walkthrough.md` -- worked
  example using this crate's host-side composition.
