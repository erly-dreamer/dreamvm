# erly-net-kernel

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`nodename/0` and `get_net_ticktime/0` have been present since early OTP;
`get_state/0` is available since OTP 25.0, so covered by our OTP-26+ peer floor; see
Deferred for `nodes_info/0`)

## What this crate is

The sans-io codec for the query-only surface of the OTP `net_kernel`
module:

- `net_kernel:nodename/0` -- returns the local node atom (`State#state.node`)
  via `gen_server:call`. Internal function (`-doc false`), present since
  early OTP. When called via RPC against a peer, returns that peer's own
  node name. Returns the atom `ignored` when the gen_server is unavailable
  (decoded as `NodeName::Ignored`).
- `net_kernel:get_state/0` -- returns a distribution state map describing
  how distribution is running on the peer (available since OTP 25.0,
  so covered by our OTP-26+ peer floor). Returns bare atom `ignored` on a race
  path (decoded as `StartedKind::No`).
- `net_kernel:get_net_ticktime/0` -- returns the current net tick time
  in seconds, whether a tick time change is in progress, or `ignored` if
  distribution is not running.
- `net_kernel:allowed/0` -- returns the list of explicitly allowed nodes,
  or `ignored` when the gen_server is unavailable. Available since OTP 26.0
  (exported; documented since OTP 28.0).

This crate owns the wire encoders, the reply decoders, the typed reply
shapes, and the codec error type. Pure functions over `erly_etf::Term`;
no I/O, no connection management, no `Adapter`.

Two consumer profiles compose against this surface:

- **Blocking**: `erly-net-kernel-blocking::NetKernelClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives the
  RPC round trip, and feeds the reply through these decoders. Tool
  builders that want a synchronous client use that crate.
- **Sans-io**: `erly-cluster` or similar, when its session surface
  widens to include `net_kernel` queries.

ADR 0017 is the sans-io / -live split this crate follows: each
phase-9.5 BIF-query wrapper ships as a codec at layer 4 + a live
client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/net_kernel.erl`:
  - `nodename/0` declaration line 282; handler lines 1242-1243;
    `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
  - `get_state/0` spec lines 324-327; function lines 328-339;
    handler lines 1322-1343; `since => OTP 25.0` annotation line 323
  - `get_net_ticktime/0` spec lines 462-464; function lines 465-466;
    `ticktime_res/1` helper lines 680-682; `handle_call(ticktime, ...)`
    lines 1256-1259
  - `allowed/0` spec lines 274-275; declaration line 276;
    handler lines 1222-1223; `since => OTP 28.0` annotation line 273
  - `nodes_info/0` declaration lines 378-380; internal `get_nodes_info/0`
    lines 2779-2782 (`-doc false`, not included at v0.1; see Deferred)

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF, all zero-argument.
pub fn encode_nodename_call() -> RpcEnvelope;
pub fn encode_get_state_call() -> RpcEnvelope;
pub fn encode_get_net_ticktime_call() -> RpcEnvelope;
pub fn encode_allowed_call() -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // Term::Nil for all four (zero-arg BIFs)
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed reply shapes.
pub enum NodeName {
    Named(Atom),  // normal node name atom
    Ignored,      // gen_server unavailable sentinel
}

pub struct DistState {
    pub started: StartedKind,
    pub name: Option<Atom>,           // None when started = No
    pub name_type: Option<NameType>,  // None when started = No
    pub name_domain: Option<NameDomain>, // None when started = No
}

pub enum StartedKind { Static, Dynamic, No }
pub enum NameType { Static, Dynamic }
pub enum NameDomain { Shortnames, Longnames }

pub enum NetTicktime { Seconds(u64), ChangingTo(u64), Ignored }

pub enum AllowedNodes {
    Open,                   // {ok, []} -- any same-cookie node may connect
    Restricted(Vec<Atom>),  // {ok, [node(), ...]} -- explicit allow-list
    Ignored,                // bare `ignored` atom -- gen_server unavailable
}

// Decoders -- one per BIF.
pub fn parse_nodename_reply(
    term: Term, call: &'static str,
) -> Result<NodeName, NetKernelError>;

pub fn parse_get_state_reply(
    term: Term, call: &'static str,
) -> Result<DistState, NetKernelError>;

pub fn parse_get_net_ticktime_reply(
    term: Term, call: &'static str,
) -> Result<NetTicktime, NetKernelError>;

pub fn parse_allowed_reply(
    term: Term, call: &'static str,
) -> Result<AllowedNodes, NetKernelError>;
```

### `nodename` reply shape

OTP returns the atom stored in `State#state.node`
(`net_kernel.erl` lines 1242-1243). This is a bare atom on the wire
(e.g. `'peer@host'`). The decoder maps:
- `atom("ignored")` -> `Ok(NodeName::Ignored)` (gen_server unavailable;
  `request/1` fell through to `retry_request_maybe/1`, lines 760-771).
- `atom()` -> `Ok(NodeName::Named(a))`.
- Any other shape -> `Err(UnexpectedReply)`.

**Wire ambiguity**: a real Erlang node literally named `ignored` is
indistinguishable from the sentinel on the wire at this layer. OTP collapses
both cases in `retry_request_maybe/1`, and the typed surface reflects that
ambiguity faithfully. The atom `ignored` is not a valid Erlang node name
(no `@` separator), so the ambiguity is not practically reachable.

### `get_state` reply shape

OTP 25.0+ returns a map (`net_kernel.erl` lines 1339-1342):
`#{started => Started, name => Name, name_type => NameType,
name_domain => NameDomain}`.

When distribution is fully off, only `#{started => no}` is returned
(lines 329-333 short-circuit before reaching the gen_server); the other
keys are absent.

- **`started`**: `static` (supervisor is `net_sup`, i.e. `-name`/`-sname`
  startup) | `dynamic` (started via `net_kernel:start/1,2`) | `no`
  (distribution not running). Unknown atoms surface as `DecodeState`.
- **`name`**: the atom node name, or the atom `undefined` when `name_type`
  is `dynamic` and no peer has assigned a name yet. Preserved as an
  `Option<Atom>`; `undefined` maps to `Some(atom("undefined"))` (it is
  present in the map, so `Some`).
- **`name_type`**: `static` | `dynamic`. Unknown atoms surface as
  `DecodeState`.
- **`name_domain`**: `shortnames` | `longnames`. Unknown atoms surface as
  `DecodeState`.

Missing required keys surface as `MissingStateKey`. The three optional
keys (`name`, `name_type`, `name_domain`) are only required when
`started != no`.

### `get_net_ticktime` reply shape

OTP's `get_net_ticktime/0` returns the tick time in seconds (post-
`ticktime_res/1` conversion from the raw millisecond gen_server reply).
The raw `handle_call(ticktime, ...)` handler (`net_kernel.erl` lines
1256-1259) returns the internal tick time in milliseconds. `get_net_ticktime/0`
(`net_kernel.erl` lines 465-466) passes that reply through `ticktime_res/1`
(`net_kernel.erl` lines 680-682), which applies `div 1000` to produce
seconds before returning. This conversion happens on whichever node
`get_net_ticktime/0` runs -- when called via RPC against a peer, it runs
on the peer. The wire reply our crate receives is therefore already in
seconds; no client-side conversion is needed. The wire forms:

- `pos_integer()` (seconds) -> `NetTicktime::Seconds(n)`.
- `{ongoing_change_to, pos_integer()}` (seconds) ->
  `NetTicktime::ChangingTo(n)`.
- `ignored` atom -> `NetTicktime::Ignored`.

Any other shape -> `Err(UnexpectedReply)`. Non-positive integers in
either position are also `UnexpectedReply` (OTP type is `pos_integer()`).

### `allowed` reply shape

OTP's `allowed/0` calls `request(allowed)`, which calls
`gen_server:call(net_kernel, allowed, infinity)`. The handler returns
`{ok, State#state.allowed}` where `Allowed` is the list of explicitly
allowed node names (`net_kernel.erl` lines 1222-1223). Per the OTP doc
(lines 270-271): "If empty list is returned, it means that any node using
the same cookie will be able to connect."

Wire shapes and decoder mappings:
- `{ok, []}` -> `Ok(AllowedNodes::Open)`.
- `{ok, [node(), ...]}` -> `Ok(AllowedNodes::Restricted(atoms))`.
- `ignored` (bare atom) -> `Ok(AllowedNodes::Ignored)` (same
  `retry_request_maybe/1` path as `nodename/0`).
- Any other shape, or a non-atom element in the node list ->
  `Err(UnexpectedReply)`.

OTP spec: `-spec allowed() -> {ok, Nodes} | ignored when Nodes :: [node()].`
(`net_kernel.erl` lines 274-275). Available since OTP 26.0 (exported);
documented with `since => OTP 28.0` annotation. The handler shape is
identical across OTP 26.0-29.0.

### Error type

```text
pub enum NetKernelError {
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    MissingStateKey { call: &'static str, key: &'static str },
    DecodeState { call: &'static str, field: &'static str, got: TermDescription },
}
```

The blocking wrapping (`erly-net-kernel-blocking::NetKernelClientError`) re-surfaces
all four variants verbatim and adds five blocking-only variants (`Connect`,
`Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`). `From<NetKernelError>` lets
blocking methods `?`-propagate.

The former `RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012), so the encode path
cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same input always
   produces same output. No interior mutability, no I/O, no `Adapter`.
2. **`#{started => no}` short-circuits.** When `started = no` the
   remaining keys are not required. The decoder returns a `DistState`
   with all optional fields `None` without requiring or checking the
   absent keys.
3. **Unknown enum atoms -> `DecodeState`.** New OTP versions may add
   variants to `started`, `name_type`, or `name_domain`. Unknown atoms
   surface as `DecodeState` rather than a silent truncation or panic.
4. **`name = undefined` preserved.** The atom `undefined` in the `name`
   field means "dynamic mode, no peer yet assigned a name." The decoder
   surfaces this as `Some(atom("undefined"))`, not `None` -- the field
   is present in the map.
5. **Ticktime reply is seconds.** The wire reply is in seconds (post-
   `ticktime_res/1` conversion from the raw millisecond gen_server reply).
   No client-side conversion is applied.

## Out of scope

### Known gaps (in-domain, not yet implemented)

Tracked in `docs/process/backlog.md` under "BIF codec mutation
gap." The `Status: ready` claim is in tension with these gaps.

- **Mutation BIFs.** `connect_node/1`, `disconnect/1`,
  `setopts/2`, `set_net_ticktime/1,2`, `allow/1`. Same module,
  same RPC codec shape as the shipped query BIFs. The
  `erly-supervisor` codec ships mutation BIFs in its codec. A
  tool builder managing a remote peer's distribution settings
  would expect to call these via the same client. No engineering
  blocker.
- **Lifecycle BIFs.** `start/1,2`, `stop/0`. Server lifecycle
  boot; on a standard OTP node `net_kernel` is already started.
  Calling these via RPC is unusual but not unreasonable for
  cluster management tooling. No engineering blocker.

### Out of domain

- **Blocking drive loop.** `NetKernelClient`, `connect`, `peer`, `close`,
  and the four blocking-only error variants live in
  `erly-net-kernel-blocking`. ADR 0017 split that surface out so the
  sans-io property is preserved by construction.
- **Subscription / event stream.** `monitor_nodes/1,2` delivers async
  `nodeup`/`nodedown` messages; a push-event surface requires a
  different abstraction than synchronous RPC. Out of domain for this
  codec pair.
- **`node_info/1,2`.** Returns per-node connection stats for a single
  named node. The `address` field is an opaque `#net_address{}` record
  (`net_kernel.erl` line 355) that is explicitly internal. Out of domain
  for this codec at v0.1; decoding opaque internal records is fabrication.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation rule.
  Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **`net_kernel:nodes_info/0`.** Returns `{ok, [{node(), [node_info()]}]}`
  for all currently-connected dist nodes, where each `node_info()` item
  includes `{address, #net_address{}}` (`net_kernel.erl` lines 354-360).
  The `#net_address{}` record has an `address` field that is explicitly
  `%% opaque address` (`kernel/include/net_address.hrl` line 28). The
  full record (`address`, `host`, `protocol`, `family`) is internal OTP
  structure and is marked `-doc false` (line 378). *Engineering reason:*
  decoding the `address` field correctly without committed real-OTP
  fixtures and OTP-source verification would be fabrication. The
  `host`, `protocol`, `family` fields are decodeable, but a partial typed
  struct that silently drops `address` while claiming to model
  `nodes_info` is misleading. Deferred until committed fixtures from
  real OTP verify the full `#net_address{}` on-wire encoding across
  multiple protocol backends (inet, inet6, etc.).

## Definition of done for v0.1

- All four encoders return correctly-shaped `RpcEnvelope`s per the
  OTP source citations above.
- All four decoders implemented: `nodename`, `get_state`,
  `get_net_ticktime`, `allowed`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover:
  - `nodename` (bare atom -> Named, bare `ignored` -> Ignored, non-atom -> UnexpectedReply);
  - `get_state` (full static/shortnames, full dynamic/longnames,
    `started => no`, `ignored` atom -> No state, unknown started/name_type/name_domain atoms,
    missing required keys, non-map reply, `undefined` name preserved);
  - `get_net_ticktime` (bare pos_integer, ongoing_change_to tuple,
    `ignored`, wrong tuple tag, non-pos int in tuple, unknown atom,
    nil/list reply, negative integer);
  - `allowed` (`{ok, []}` -> Open, `{ok, [node()]}` -> Restricted single,
    `{ok, [n1, n2]}` -> Restricted multi, `ignored` -> Ignored,
    non-ok tuple -> UnexpectedReply, bare integer -> UnexpectedReply,
    non-atom in node list -> UnexpectedReply).
- Differential oracle (ADR 0008 + ADR 0017): committed under
  `crates/erly-net-kernel/tests/fixtures/net_kernel_oracle.toml`.
  9 scenarios covering all four BIF decoders: nodename Named/Ignored,
  get_state Static-longnames/No, get_net_ticktime Seconds/Ignored,
  allowed Open/Restricted/Ignored. Generated by
  `cargo xtask gen-net-kernel-oracle` against OTP 29.0.1.
  The shortnames NameDomain path is not covered by the oracle (the
  probe controller must use longnames to reach the distributed peer
  via rpc:call); the shortnames path is covered by the hand-built
  decoding unit tests via constructed Term values.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`; same-layer
  DAG over `erly-rpc` per ADR 0009 (no `erly-erldist` dep).
- All five workspace gates green.
- Scope-doc Status set to `ready`; roadmap at-a-glance row reflects
  the pair and ADR 0017 reference.

## Trust model

Per-format crate tier. The decoders trust their input is the bytes of a
real OTP reply (delivered by an authenticated peer, via a
verified-cookie dist channel). Malformed bytes surface as
`NetKernelError::UnexpectedReply`, `MissingStateKey`, or `DecodeState`,
not panics. No DoS hardening, no adversarial-input expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of work each;
  live consumers serialise calls per session but the BIF round-trip
  dominates total cost. All three BIFs take no arguments; encoding is
  trivially cheap. `get_state` decodes a small fixed-size map; decoding
  cost is constant.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a
  workload that issues hundreds of calls per second against a hot path,
  or a consumer that needs sub-microsecond decode latency.

## Test strategy

- **Unit tests of encoders** (`tests/encoding.rs`): call `encode_*_call`
  and assert the `(module, function, args)` shape directly. Sans-io.
- **Unit tests of decoders** (`tests/decoding.rs`): construct reply
  `Term` values directly and call `parse_*_reply` functions; assert typed
  results and per-error-variant shape. Sans-io; no `Adapter`, no
  `NetKernelClient`. All four BIFs covered including `allowed/0`'s
  three reply shapes (Open, Restricted, Ignored) and malformed inputs.
- **Blocking-driven invariants** (in `erly-net-kernel-blocking::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover lifecycle
  invariants and reply-shape envelopes for each BIF, including
  `allowed()`.
- **Real-OTP integration** (in `erly-net-kernel-blocking::tests::realotp`):
  end-to-end against an `OtpFixture` ephemeral node, covering all four
  BIFs. The `-blocking` crate inherits oracle discipline per ADR 0016
  (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`, ADR 0008 + ADR 0017):
  drives `cargo xtask gen-net-kernel-oracle` to regenerate
  `tests/fixtures/net_kernel_oracle.toml` from the real OTP runtime.
  The test decodes each committed `reply_hex` with erly-etf and feeds
  it through the matching `parse_*_reply` decoder. Assertions are
  against typed shape invariants (not exact byte values):
  nodename Named contains '@'; get_state dist peer has started=Static
  and name_domain=Longnames; get_net_ticktime Seconds > 0; allowed
  Restricted list non-empty. The shortnames NameDomain path is covered
  by the hand-built unit tests; see the oracle source for rationale.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`): 4
  proptest cases (256 each) covering all four BIF decoders:
  `nodename` (Named/Ignored), `get_net_ticktime` (Seconds/ChangingTo/
  Ignored), `allowed` (Open/Restricted/Ignored), and `get_state`
  (both the `#{started => no}` single-key path and the full four-key
  started map path). Exercises the map-key dispatch in `get_state` and
  the `ongoing_change_to` tuple path in `get_net_ticktime`.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync` (pure
functions). Sans-io per ADR 0002 -- this crate is foundation-tier for
the `net_kernel` codec.

## Open questions

1. **`nodes_info/0` decoder.** A tool builder inspecting cluster
   topology would want `nodes_info`. The engineering blocker is the
   opaque `#net_address{}` record. Deferred until OTP documents the
   on-wire encoding and committed fixtures verify the shape across
   protocol backends.
2. **Cluster delegation.** `erly-cluster` does not currently expose
   `net_kernel` verbs; the codec ships ready for that delegation when
   cluster's session surface widens.

## Notes on design choices

- **No zero-arg helpers.** All three BIFs are zero-argument; the
  encoders take no parameters and directly return an `RpcEnvelope`. No
  helper constructors are needed (contrast with `erly-supervisor`'s
  `sup_local` / `sup_pid`).
- **`name = undefined` as `Some`.** When `name_type = dynamic` and no
  peer has connected, OTP puts the atom `undefined` in the map under
  the `name` key (lines 1330-1332). Mapping this to `None` would collapse
  two distinct cases: "distribution not running" (key absent) and
  "dynamic mode, no name yet" (key present with `undefined`). Preserving
  `Some(atom("undefined"))` keeps them distinct.
- **DecodeState for unknown enum atoms.** OTP could add new values to
  `started`, `name_type`, or `name_domain` in future releases. Surfacing
  unknowns as `DecodeState` rather than silently mapping to a catch-all
  variant avoids false confidence; the caller can decide whether to
  tolerate or escalate.
- **Ticktime in seconds, not milliseconds.** The OTP source applies
  `div 1000` inside `ticktime_res/1` (`net_kernel.erl` lines 680-682)
  after the raw millisecond gen_server reply (`handle_call(ticktime, ...)`
  lines 1256-1259). We call `net_kernel:get_net_ticktime/0` via RPC,
  which runs `ticktime_res/1` on whichever node `get_net_ticktime/0`
  executes. The wire reply is therefore in seconds; no client-side
  conversion is applied or needed.
- **No `erly-erldist` dep.** The sans-io codec needs only
  `erly-symbols`, `erly-etf`, and `erly-rpc`. Same-layer DAG over
  `erly-rpc` per ADR 0009. The live sibling pulls in the dist stack.
