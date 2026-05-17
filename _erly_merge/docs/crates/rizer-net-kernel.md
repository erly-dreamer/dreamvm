# rizer-net-kernel

Status: ready (ADR 0017 pair)
Release: v0.1
Layer: 4 (depends on `rizer-symbols`, `rizer-etf`, `rizer-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`nodename/0` and `get_net_ticktime/0` have been present since early OTP;
`get_state/0` is available since OTP 25.0 -- within our peer floor; see
Deferred for `nodes_info/0`)

## What this crate is

The sans-io codec for the query-only surface of the OTP `net_kernel`
module:

- `net_kernel:nodename/0` -- returns the local node atom (`State#state.node`)
  via `gen_server:call`. Internal function (`-doc false`), present since
  early OTP. When called via RPC against a peer, returns that peer's own
  node name.
- `net_kernel:get_state/0` -- returns a distribution state map describing
  how distribution is running on the peer (available since OTP 25.0,
  within our OTP-26+ peer floor).
- `net_kernel:get_net_ticktime/0` -- returns the current net tick time
  in seconds, whether a tick time change is in progress, or `ignored` if
  distribution is not running.

This crate owns the wire encoders, the reply decoders, the typed reply
shapes, and the codec error type. Pure functions over `rizer_etf::Term`;
no I/O, no connection management, no `Adapter`.

Two consumer profiles compose against this surface:

- **Live**: `rizer-net-kernel-live::NetKernelLive` owns a
  `rizer-erldist-blocking` adapter, calls these encoders, drives the
  RPC round trip, and feeds the reply through these decoders. Tool
  builders that want a synchronous client use that crate.
- **Sans-io**: `rizer-cluster` or similar, when its session surface
  widens to include `net_kernel` queries.

ADR 0017 is the sans-io / -live split this crate follows: each
phase-9.5 BIF-query wrapper ships as a codec at layer 4 + a live
client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/net_kernel.erl`:
  - `nodename/0` declaration line 282; handler lines 1242-1243
  - `get_state/0` spec lines 324-327; function lines 328-339;
    handler lines 1322-1343; `since => OTP 25.0` annotation line 323
  - `get_net_ticktime/0` spec lines 462-464; function lines 465-466;
    `ticktime_res/1` helper lines 680-682; `handle_call(ticktime, ...)`
    lines 1256-1259
  - `nodes_info/0` declaration lines 378-380; internal `get_nodes_info/0`
    lines 2779-2782 (`-doc false`, not included at v0.1; see Deferred)

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF, all zero-argument.
pub fn encode_nodename_call() -> RpcEnvelope;
pub fn encode_get_state_call() -> RpcEnvelope;
pub fn encode_get_net_ticktime_call() -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // Term::Nil for all three (zero-arg BIFs)
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed reply shapes.
pub struct DistState {
    pub started: StartedKind,
    pub name: Option<Atom>,         // None when started = No
    pub name_type: Option<NameType>, // None when started = No
    pub name_domain: Option<NameDomain>, // None when started = No
}

pub enum StartedKind { Static, Dynamic, No }
pub enum NameType { Static, Dynamic }
pub enum NameDomain { Shortnames, Longnames }

pub enum NetTicktime { Seconds(u64), ChangingTo(u64), Ignored }

// Decoders -- one per BIF.
pub fn parse_nodename_reply(
    term: Term, call: &'static str,
) -> Result<Atom, NetKernelError>;

pub fn parse_get_state_reply(
    term: Term, call: &'static str,
) -> Result<DistState, NetKernelError>;

pub fn parse_get_net_ticktime_reply(
    term: Term, call: &'static str,
) -> Result<NetTicktime, NetKernelError>;
```

### `nodename` reply shape

OTP returns the atom stored in `State#state.node`
(`net_kernel.erl` lines 1242-1243). This is a bare atom on the wire
(e.g. `'peer@host'`). The decoder maps:
- `atom()` -> `Ok(Atom)`.
- Any other shape -> `Err(UnexpectedReply)`.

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

### Error type

```text
pub enum NetKernelError {
    UnexpectedReply { call: &'static str, term: Box<Term> },
    MissingStateKey { call: &'static str, key: &'static str },
    DecodeState { call: &'static str, field: &'static str, got: TermDescription },
    RpcEncode(RpcEncodeError),
}
```

The live wrapping (`rizer-net-kernel-live::NetKernelLiveError`) re-surfaces
all four variants verbatim and adds four live-only variants (`Connect`,
`Adapter`, `RpcTimeout`, `NodeDown`). `From<NetKernelError>` lets live
methods `?`-propagate.

`RpcEncode` is theoretically reachable only when `Rpc::call` rejects a
`creation == 0` local-caller identity, which the wire layer never produces
(ADR 0012). Stays in the enum for type-system honesty.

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

### Out of domain

- **Live drive loop.** `NetKernelLive`, `connect`, `peer`, `close`,
  and the four live-only error variants live in
  `rizer-net-kernel-live`. ADR 0017 split that surface out so the
  sans-io property is preserved by construction.
- **Mutating / lifecycle operations.** `net_kernel:start/1,2`,
  `stop/0`, `connect_node/1`, `disconnect/1`, `setopts/2`,
  `set_net_ticktime/1,2`, `allow/1`, `monitor_nodes/1,2` are either
  lifecycle control or subscription operations. This is a read-only
  query codec; these belong to a future `rizer-net-kernel-control`
  if a consumer profile surfaces.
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
  `nodes_info` is misleading. Earns its place when a consumer profile
  surfaces AND when committed fixtures from real OTP verify the full
  `#net_address{}` on-wire encoding across multiple protocol backends
  (inet, inet6, etc.).

## Definition of done for v0.1

- All three encoders return correctly-shaped `RpcEnvelope`s per the
  OTP source citations above.
- All three decoders implemented: `nodename`, `get_state`,
  `get_net_ticktime`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover: `nodename` (bare atom, non-atom);
  `get_state` (full static/shortnames, full dynamic/longnames,
  `started => no`, unknown started/name_type/name_domain atoms,
  missing required keys, non-map reply, `undefined` name preserved);
  `get_net_ticktime` (bare pos_integer, ongoing_change_to tuple,
  `ignored`, wrong tuple tag, non-pos int in tuple, unknown atom,
  nil/list reply, negative integer).
- Real-fixture / differential oracle: live-side integration tests in
  `rizer-net-kernel-live::tests::realotp` validate end-to-end against
  an OTP node; per ADR 0016 the codec itself does not need a separate
  committed-oracle file at v0.1.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`; same-layer
  DAG over `rizer-rpc` per ADR 0009 (no `rizer-erldist` dep).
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
  `NetKernelLive`.
- **Live-driven invariants** (in `rizer-net-kernel-live::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover lifecycle
  invariants and reply-shape envelopes for each BIF.
- **Real-OTP integration** (in `rizer-net-kernel-live::tests::realotp`):
  end-to-end against an `OtpFixture` ephemeral node. Per ADR 0016, no
  separate codec oracle.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync` (pure
functions). Sans-io per ADR 0002 -- this crate is foundation-tier for
the `net_kernel` codec.

## Open questions

1. **`nodes_info/0` decoder.** A tool builder inspecting cluster
   topology would want `nodes_info`. The engineering blocker is the
   opaque `#net_address{}` record. If a consumer profile surfaces and
   OTP documents the on-wire encoding of `net_address`, this earns its
   place; otherwise it stays deferred.
2. **Cluster delegation.** `rizer-cluster` does not currently expose
   `net_kernel` verbs; the codec ships ready for that delegation when
   cluster's session surface widens.

## Notes on design choices

- **No zero-arg helpers.** All three BIFs are zero-argument; the
  encoders take no parameters and directly return an `RpcEnvelope`. No
  helper constructors are needed (contrast with `rizer-supervisor`'s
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
- **No `rizer-erldist` dep.** The sans-io codec needs only
  `rizer-symbols`, `rizer-etf`, and `rizer-rpc`. Same-layer DAG over
  `rizer-rpc` per ADR 0009. The live sibling pulls in the dist stack.
