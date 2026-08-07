# erly-net-kernel

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`,
`erly-inet-opts`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`nodename/0` and `get_net_ticktime/0` have been present since early OTP;
`get_state/0` is available since OTP 25.0, so covered by our OTP-26+ peer floor; see
Deferred for `nodes_info/0`)

## What this crate is

The sans-io codec for the OTP `net_kernel` module: the query surface plus
the mutation BIFs. `set_net_ticktime` and `allow` are safely oracle-able
on a single node; `setopts` is covered by unit + mock tests, with its
oracle / real-OTP coverage deferred on the same 2-node-dist blocker as
`connect_node` / `disconnect` (a faithful `setopts` probe needs a second
connected peer -- see Test strategy).

Query BIFs:

- `net_kernel:nodename/0` -- returns the local node atom (`State#state.node`)
  via `gen_server:call`. Internal function (`-doc false`), present since
  early OTP. When called via RPC against a peer, returns that peer's own
  node name. Returns the atom `ignored` when the gen_server is unavailable
  (decoded as `NodenameOutcome::Ignored`).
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
- `net_kernel:dflag_unicode_io/1` -- C-implemented BIF
  (`erts/emulator/beam/dist.c:6669-6685`) returning `true` when the
  pid's dist entry is the local node or carries `DFLAG_UNICODE_IO`
  (`0x1000`, `erts/emulator/beam/dist.h:42`); `false` otherwise. Not
  gen_server-backed, so the bare atom `ignored` is not part of its
  reply shape. Takes a `pid()` argument per the OTP spec.

Mutation BIFs:

- `net_kernel:set_net_ticktime/1,2` -- changes the net tick time, optionally
  over a transition period. Returns `unchanged`, `change_initiated`,
  `{ongoing_change_to, NewNetTicktime}`, or `ignored`.
- `net_kernel:allow/1` -- extends the peer's allow-list (which nodes may
  connect). Returns `ok`, `error`, or `ignored`.
- `net_kernel:setopts/2` -- sets inet socket options on a connected node's
  distribution socket, or (target `new`) on all future connections. Takes
  a typed `&[InetOpt]` from `erly-inet-opts`. Returns `ok`,
  `{error, Reason}`, or `ignored`.

This crate owns the wire encoders, the reply decoders, the typed reply
shapes, and the codec error type. Pure functions over `erly_etf::Term`;
no I/O, no connection management, no `Adapter`.

Two caller profiles compose against this surface:

- **Blocking**: `erly-net-kernel-blocking::NetKernelClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives the
  RPC round trip, and feeds the reply through these decoders. Tool
  builders that want a synchronous client use that crate.
- **Sans-io**: `erly-cluster` or similar, when its session surface
  widens to include `net_kernel` queries.

ADR 0017 is the sans-io / -live split this crate follows: each
live-node BIF-query wrapper ships as a codec at layer 4 + a live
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
  - `dflag_unicode_io/1` spec line 233; C BIF in
    `erts/emulator/beam/dist.c` lines 6669-6685; `DFLAG_UNICODE_IO`
    flag value `0x1000` defined in `erts/emulator/beam/dist.h` line 42
  - `set_net_ticktime/1,2` spec lines 427-433, 438-443; functions
    lines 434-445; `handle_call({new_ticktime,...})` lines 1261-1312;
    `ticktime_res/1` lines 680-682
  - `allow/1` spec lines 264-265; declaration line 266;
    `handle_call({allow, Nodes}, ...)` lines 1212-1220
  - `setopts/2` spec lines 3001-3004; declaration lines 3006-3007;
    `handle_call({setopts, ...}, ...)` lines 1312-1316;
    `setopts_new/3` lines 3009-3019; `opts_node/5` lines 3113-3128
  - `nodes_info/0` declaration lines 378-380; internal `get_nodes_info/0`
    lines 2779-2782 (`-doc false`, not included at v0.1; see Deferred)

## Scope

### Crate-wide shape

```text
// Query encoders -- one per BIF, all zero-argument.
pub fn encode_nodename_call() -> RpcEnvelope;
pub fn encode_get_state_call() -> RpcEnvelope;
pub fn encode_get_net_ticktime_call() -> RpcEnvelope;
pub fn encode_allowed_call() -> RpcEnvelope;

// Pid-argument query encoder.
pub fn encode_dflag_unicode_io_call(pid: Pid) -> RpcEnvelope;  // Pid from erly-symbols

// Mutation encoders.
pub fn encode_set_net_ticktime_call(seconds: u64, transition_period: u64) -> RpcEnvelope;
pub fn encode_allow_call(nodes: Vec<Atom>) -> RpcEnvelope;
pub fn encode_setopts_call(node: Atom, opts: &[InetOpt]) -> RpcEnvelope; // node = node name or atom `new`; InetOpt from erly-inet-opts

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // Term::Nil for the four zero-arg query BIFs
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed reply shapes.
pub enum NodenameOutcome {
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

pub enum NetTicktimeChange {
    Unchanged,
    ChangeInitiated,
    OngoingChangeTo(u64),  // in-progress target; the newly requested value is discarded by OTP
    Ignored,
}

pub enum AllowOutcome { Allowed, Rejected, Ignored }

pub enum SetoptsOutcome {
    Ok,           // options applied
    Error(Atom),  // {error, Reason}: inet:posix() | noconnection | enotsup
    Ignored,      // local node not alive
}

// Query decoders -- one per BIF.
pub fn parse_nodename_reply(
    term: Term, call: &'static str,
) -> Result<NodenameOutcome, NetKernelError>;

pub fn parse_get_state_reply(
    term: Term, call: &'static str,
) -> Result<DistState, NetKernelError>;

pub fn parse_get_net_ticktime_reply(
    term: Term, call: &'static str,
) -> Result<NetTicktime, NetKernelError>;

pub fn parse_allowed_reply(
    term: Term, call: &'static str,
) -> Result<AllowedNodes, NetKernelError>;

pub fn parse_dflag_unicode_io_reply(
    term: Term, call: &'static str,
) -> Result<bool, NetKernelError>;

// Mutation decoders.
pub fn parse_set_net_ticktime_reply(
    term: Term, call: &'static str,
) -> Result<NetTicktimeChange, NetKernelError>;

pub fn parse_allow_reply(
    term: Term, call: &'static str,
) -> Result<AllowOutcome, NetKernelError>;

pub fn parse_setopts_reply(
    term: Term, call: &'static str,
) -> Result<SetoptsOutcome, NetKernelError>;
```

The `setopts` argument model (`InetOpt` and its sub-enums `Active`,
`Packet`, `Mode`, `Deliver`, `SendTimeout`, `Linger`) lives in the
layer-3 `erly-inet-opts` crate and is re-exported from this crate's
root for convenience.

### `nodename` reply shape

OTP returns the atom stored in `State#state.node`
(`net_kernel.erl` lines 1242-1243). This is a bare atom on the wire
(e.g. `'peer@host'`). The decoder maps:
- `atom("ignored")` -> `Ok(NodenameOutcome::Ignored)` (gen_server unavailable;
  `request/1` fell through to `retry_request_maybe/1`, lines 760-771).
- `atom()` -> `Ok(NodenameOutcome::Named(a))`.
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

### `dflag_unicode_io` reply shape

OTP's `dflag_unicode_io/1` is a C-implemented BIF (registered in
`erts/emulator/beam/bif.tab` against the `net_kernel` module; the
Erlang stub at `net_kernel.erl` lines 235-236 raises `undef`). The C
BIF in `erts/emulator/beam/dist.c` lines 6669-6685:

```c
BIF_RETTYPE net_kernel_dflag_unicode_io_1(BIF_ALIST_1)
{
    DistEntry *de;
    Uint64 f;
    if (is_not_pid(BIF_ARG_1)) {
        BIF_ERROR(BIF_P, BADARG);
    }
    de = pid_dist_entry(BIF_ARG_1);
    ASSERT(de != NULL);
    if (de == erts_this_dist_entry) {
        BIF_RET(am_true);
    }
    erts_de_rlock(de);
    f = de->dflags;
    erts_de_runlock(de);
    BIF_RET(((f & DFLAG_UNICODE_IO) ? am_true : am_false));
}
```

Returns the bare atoms `true` or `false`: `true` when the pid's
originating node is the local node (`erts_this_dist_entry`) or the dist
channel to it carries `DFLAG_UNICODE_IO` (`0x1000`,
`erts/emulator/beam/dist.h` line 42); `false` otherwise. A non-pid
argument raises `badarg`, which over RPC surfaces as a
`{badrpc, {'EXIT', badarg}}` envelope that the decoder lifts into
`BadRpc` via the standard first-check.

Unlike the gen_server-backed queries, this BIF does not route through
`request/1` / `retry_request_maybe/1`, so the bare atom `ignored` is
not part of its documented reply shape. If a future OTP build returned
`ignored`, the decoder surfaces it as `UnexpectedReply` rather than
coercing to a boolean -- a sentinel the BIF does not produce today is
a wire-shape mismatch, not a typed answer (see the "Coercing malformed
input at a format boundary" pitfall in `AGENTS.md`).

OTP spec (`net_kernel.erl` line 233):
`-spec dflag_unicode_io(pid()) -> boolean().`

Reference: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1` spec
line 233; C BIF in `erts/emulator/beam/dist.c` lines 6669-6685;
`DFLAG_UNICODE_IO` defined in `erts/emulator/beam/dist.h` line 42.

### `set_net_ticktime` reply shape

OTP's `set_net_ticktime/2` sends `request({new_ticktime, T*1000, TP*1000})`
(seconds converted to milliseconds) and the `handle_call({new_ticktime, T,
TP}, ...)` handler (`net_kernel.erl` lines 1261-1312) replies with one of
three documented forms, plus the general `ignored` sentinel any `request/1`
call can produce:

- `unchanged` -- the requested tick time already matches the current value
  (lines 1261-1263).
- `change_initiated` -- a transition to the new tick time has begun
  (lines 1264-1300).
- `{ongoing_change_to, NewNetTicktime}` -- a change is already in progress;
  **the newly requested `T`/`TP` are discarded by OTP** and the reply
  carries the in-progress target, not the caller's request (lines
  1306-1311).
- `ignored` (bare atom) -- gen_server unavailable; same
  `retry_request_maybe/1` sentinel path as `nodename/0` and `allowed/0`.
  `ticktime_res/1` (lines 680-682) passes any atom through unchanged, so
  this sentinel survives the seconds conversion undisturbed.

`encode_set_net_ticktime_call` always encodes the explicit-arity-2 form;
a caller wanting `set_net_ticktime/1` semantics passes `60`
(`?DEFAULT_TRANSITION_PERIOD`, `net_kernel.erl` line 98) for
`transition_period`.

Any other shape, or a non-positive integer inside the `ongoing_change_to`
tuple, is `Err(UnexpectedReply)`.

Reference: `lib/kernel/src/net_kernel.erl::set_net_ticktime/1,2` lines
434-445; spec lines 427-433, 438-443; `handle_call({new_ticktime,...})`
lines 1261-1312; `ticktime_res/1` lines 680-682.

### `allow` reply shape

OTP's `allow/1` sends `request({allow, Nodes})`; the handler
(`net_kernel.erl` lines 1212-1220) checks `all_atoms(Nodes)`:

- `ok` -- every element of `Nodes` was an atom; the allow-list is extended
  (`lists:uniq(State#state.allowed ++ Nodes)`). Passing `Nodes = []` is a
  documented no-op ("[p]assing `Nodes` as an empty list has never any
  affect at all", doc lines 259) and is the safe way to observe the `ok`
  reply without mutating the peer's allow-list.
- `error` -- at least one element of `Nodes` was not an atom; no state
  change.
- `ignored` (bare atom) -- gen_server unavailable; same sentinel path as
  `nodename/0` and `allowed/0`.

**One-way mutation.** Per OTP doc lines 253-257: once the allow-list is
non-empty, it is not possible to remove nodes from it, and any node not
in the list will be rejected on future connection attempts. A caller
passing a non-empty `nodes` list is making a permanent restriction for the
peer's lifetime.

Any other shape is `Err(UnexpectedReply)`.

Reference: `lib/kernel/src/net_kernel.erl::allow/1` line 266; spec lines
264-265; `handle_call({allow, Nodes}, ...)` lines 1212-1220.

### `setopts` reply shape

OTP's `setopts(Node, Opts)` sends `request({setopts, Node, Opts})`. `Node`
is either a connected node-name atom or the atom `new` (apply to future
connections); `Opts` is an inet-option list. The two routing clauses are
`handle_call({setopts, new, Opts}, ...)` -> `setopts_new/3`
(`net_kernel.erl` lines 1312-1313) and `handle_call({setopts, Node, Opts},
...)` -> `opts_node(setopts, ...)` (lines 1315-1316). The documented
return is `ok | {error, Reason} | ignored` (spec lines 3001-3004):

- `ok` -- the options were applied (`SetoptsOutcome::Ok`). For `new`,
  `setopts_new/3` first applies the options to the listen socket(s), then
  aggregates the per-owner replies from pending connections via
  `handle_async_response/4` (lines 2953-2980) and replies `ok` when the
  last owner responds (lines 3009-3084). For a connected node it is the
  pass-through of `inet:setopts/2`'s `ok`.
- `{error, Reason}` -- `SetoptsOutcome::Error(Reason)`. `Reason` is an
  `inet:posix()` atom, `noconnection` (`Node` was not a connected node --
  `opts_node/5` lines 3113-3128), or `enotsup` (a listen-socket module
  lacked `setopts` -- `setopts_on_listen/2` lines 3021-3030). A non-atom
  `Reason` is a structural mismatch and surfaces as `UnexpectedReply` (we
  do not coerce it).
- `ignored` (bare atom) -- `SetoptsOutcome::Ignored`; the local node is not
  alive, same `retry_request_maybe/1` sentinel path as `nodename/0`.

`encode_setopts_call` encodes `Opts` via `erly_inet_opts::opts_to_term`;
the `Node` argument is encoded as a bare atom (pass `Atom::known("new")`
for the future-connections target).

Any other shape is `Err(UnexpectedReply)`.

Reference: `lib/kernel/src/net_kernel.erl::setopts/2` lines 3001-3007; spec
lines 3001-3004; `handle_call({setopts, ...}, ...)` lines 1312-1316;
`setopts_new/3` lines 3009-3019; `opts_node/5` lines 3113-3128.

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
6. **`set_net_ticktime` discards the requested value while a change is
   in progress.** When a transition is already underway, OTP's handler
   ignores the caller's `T`/`TP` and returns the in-progress target
   unchanged (`net_kernel.erl` lines 1306-1311). The decoder surfaces
   this faithfully via `NetTicktimeChange::OngoingChangeTo` rather than
   echoing back the caller's request.
7. **`allow` is a one-way mutation.** OTP does not support removing
   nodes from the allow-list once non-empty. The codec does not attempt
   to hide or soften this; it is documented on the encoder and the reply
   type.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom` (from `erly-symbols`) -- the identity type this crate's public
  signatures take and return.

## Out of scope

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
- **`net_kernel:connect_node/1`, `net_kernel:disconnect/1`.** Both take a
  target `node()` argument that must be a real, already-connected (or
  connectable) peer distinct from the RPC caller and the RPC target for
  the result to be meaningful (`connect_node/1` spec lines 716-717,
  function clause line 719: `boolean() | ignored`; `disconnect/1` line
  696: `request({disconnect, Node})`). *Engineering reason
  (needs-second-node):*
  a single-node oracle fixture cannot exercise these -- the codec would
  either connect/disconnect the very peer carrying the RPC call (a
  self-defeating shape: `disconnect/1` targeting the RPC caller's own node
  tears down the channel the reply needs to travel back on) or require a
  three-node topology (controller + RPC target + a distinct third peer)
  that the oracle harness does not provision. Deferred until a multi-node
  oracle fixture exists.
- **`net_kernel:start/1,2`, `net_kernel:stop/0`.** *Engineering reason
  (self-defeating-over-dist / trivial-error-only oracle):* `start/1,2`
  (spec lines 825-835; function clause line 837) calls
  `erl_distribution:start/1`; called via RPC
  the target node's distribution is by construction already running (the
  RPC channel requires it), so the only reachable reply is
  `{error, {already_started, Pid}}` -- an error-only oracle outcome, which
  this arc's ship criteria explicitly excludes. `stop/0` (spec lines
  349-350) calls `erl_distribution:stop/0`, which turns the target node
  into a non-distributed node; invoked over RPC, this tears down the very
  distribution channel carrying the call before (or while) the reply is
  sent back -- self-defeating over the same transport this codec relies
  on. Both remain out of scope for this codec pair; a tool builder with a
  genuine need to bounce a peer's distribution layer should use a
  peer-local mechanism (e.g. an `os_mon`-style local control channel or a
  script invoked at deploy time), not an RPC-driven client that depends on
  the channel it is about to sever.

## Definition of done for v0.1

- Every encoder returns a correctly-shaped `RpcEnvelope` per the
  OTP source citations above (`encode_nodename_call`,
  `encode_get_state_call`, `encode_get_net_ticktime_call`,
  `encode_allowed_call`, `encode_dflag_unicode_io_call`,
  `encode_set_net_ticktime_call`, `encode_allow_call`,
  `encode_setopts_call`).
- Every decoder is implemented: `parse_nodename_reply`,
  `parse_get_state_reply`, `parse_get_net_ticktime_reply`,
  `parse_allowed_reply`, `parse_dflag_unicode_io_reply`,
  `parse_set_net_ticktime_reply`, `parse_allow_reply`,
  `parse_setopts_reply`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`), including the `set_net_ticktime` two-argument
  integer encoding (SmallInteger/Integer/BigInt tiers), the `allow`
  node-atom-list encoding, the `setopts` `[NodeOrNew, OptList]`
  two-argument shape, and the `dflag_unicode_io` pid-argument
  singleton-list shape.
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
  - `dflag_unicode_io` (`true` -> true, `false` -> false, `ignored` ->
    UnexpectedReply (the BIF is C-implemented and does not produce this
    sentinel), unknown atom -> UnexpectedReply, non-atom reply ->
    UnexpectedReply, tuple reply -> UnexpectedReply).
  - `set_net_ticktime` (`unchanged`, `change_initiated`, `ignored`,
    `ongoing_change_to` tuple with SmallInteger/BigInt inner value, wrong
    tuple tag, non-pos int in tuple, unknown atom, bare integer ->
    UnexpectedReply).
  - `allow` (`ok` -> Allowed, `error` -> Rejected, `ignored` -> Ignored,
    unknown atom -> UnexpectedReply, non-atom reply -> UnexpectedReply,
    tuple reply -> UnexpectedReply).
  - `setopts` (`ok` -> Ok, `ignored` -> Ignored, `{error, Reason}` ->
    Error(Reason) for `noconnection` / posix / `enotsup`, non-atom
    `Reason` -> UnexpectedReply, wrong tuple tag -> UnexpectedReply,
    unknown atom -> UnexpectedReply, bare integer -> UnexpectedReply).
- Differential oracle (ADR 0008 + ADR 0017): committed under
  `crates/erly-net-kernel/tests/fixtures/net_kernel_oracle.toml`.
  Scenarios cover nodename Named/Ignored, get_state Static-longnames/No,
  get_net_ticktime Seconds/Ignored, allowed Open/Restricted/Ignored,
  dflag_unicode_io true (peer-local pid) for dist_peer and nodist_peer,
  set_net_ticktime Unchanged/ChangeInitiated/OngoingChangeTo/Ignored,
  allow Allowed/Rejected/Ignored. Generated by
  `cargo xtask gen-net-kernel-oracle` against OTP 29.0.5.
  The shortnames NameDomain path is not covered by the oracle (the
  probe controller must use longnames to reach the distributed peer
  via rpc:call); the shortnames path is covered by the hand-built
  decoding unit tests via constructed Term values. The `set_net_ticktime`
  scenarios only ever increase the DistPeer's tick time (never decrease --
  see the Notes section); the `allow` `ok` scenario uses the empty-list
  no-op form so it does not permanently restrict the DistPeer's
  allow-list. The `dflag_unicode_io` oracle does not exercise the
  `false` arm (a faithful `false` scenario would need a peer connected
  to a node that did not negotiate `DFLAG_UNICODE_IO`, which is not
  practical to provision against modern OTP peers); the `false` and
  `ignored` decoder paths are covered by the hand-built decoding unit
  tests via constructed Term values.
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
  live callers serialise calls per session but the BIF round-trip
  dominates total cost. All three BIFs take no arguments; encoding is
  trivially cheap. `get_state` decodes a small fixed-size map; decoding
  cost is constant.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a
  workload that issues hundreds of calls per second against a hot path,
  or a caller that needs sub-microsecond decode latency.

## Test strategy

- **Unit tests of encoders** (`tests/encoding.rs`): call `encode_*_call`
  and assert the `(module, function, args)` shape directly. Sans-io.
  `set_net_ticktime` additionally pins the three integer-width tiers
  (SmallInteger/Integer/BigInt); `allow` pins the node-atom-list encoding
  and the empty-list no-op form; `setopts` pins the two-arg
  `[NodeOrNew, OptList]` shape for both the `new` and named-node targets
  and the empty-option-list `[]` form; `dflag_unicode_io` pins the
  single-element pid-argument list.
- **Unit tests of decoders** (`tests/decoding.rs`): construct reply
  `Term` values directly and call `parse_*_reply` functions; assert typed
  results and per-error-variant shape. Sans-io; no `Adapter`, no
  `NetKernelClient`. Every BIF is covered, including `allowed/0`'s
  three reply shapes (Open, Restricted, Ignored), `setopts/2`'s
  `ok` / `{error, Reason}` / `ignored` shapes (with a non-atom `Reason`
  rejected as `UnexpectedReply`), `dflag_unicode_io/1`'s `true` / `false`
  shapes plus `ignored` rejected as `UnexpectedReply` (the BIF is
  C-implemented and does not produce this sentinel), and malformed
  inputs. Each decoder's `is_badrpc` detection is covered in the
  "BadRpc detection" section.
- **Blocking-driven invariants** (in `erly-net-kernel-blocking::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover lifecycle
  invariants and reply-shape envelopes for each BIF, including
  `allowed()`, `dflag_unicode_io()`, `set_net_ticktime()`, `allow()`,
  and `setopts()`.
- **Real-OTP integration** (in `erly-net-kernel-blocking::tests::realotp`):
  end-to-end against an `OtpFixture` ephemeral node, covering the
  single-node-oracle-able BIFs. `set_net_ticktime` only ever increases the
  fixture's tick time (Unchanged for the current value, then
  ChangeInitiated for a strictly higher value); `allow` uses the empty-list
  no-op form. `setopts` is **not** exercised here: a faithful probe needs a
  second connected peer (target `new` persists into kernel config for the
  peer's lifetime, and a named-node target mutates the very socket carrying
  the RPC reply), the same 2-node-dist blocker as `connect_node` /
  `disconnect`; its encode/decode is covered by the unit + mock tests
  above. `dflag_unicode_io` is covered by the oracle (its `true` scenario
  runs against both peers); the `false` oracle scenario needs the same
  2-node-dist blocker (a non-`DFLAG_UNICODE_IO` peer), so the `false`
  arm is covered by the unit + mock tests above. The `-blocking` crate
  inherits oracle discipline per ADR 0016 (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`, ADR 0008 + ADR 0017):
  drives `cargo xtask gen-net-kernel-oracle` to regenerate
  `tests/fixtures/net_kernel_oracle.toml` from the real OTP runtime.
  The test decodes each committed `reply_hex` with erly-etf and feeds
  it through the matching `parse_*_reply` decoder. Assertions are
  against typed shape invariants (not exact byte values):
  nodename Named contains '@'; get_state dist peer has started=Static
  and name_domain=Longnames; get_net_ticktime Seconds > 0; allowed
  Restricted list non-empty; dflag_unicode_io asserts `true` for the
  peer-local pid on both peers; set_net_ticktime scenarios assert the
  specific Unchanged/ChangeInitiated/OngoingChangeTo(65) outcome per
  scenario; allow scenarios assert Allowed/Rejected/Ignored per scenario.
  The shortnames NameDomain path is covered
  by the hand-built unit tests; see the oracle source for rationale.
  `setopts/2` has no oracle scenario: a faithful outcome requires a second
  connected peer (see Real-OTP integration above), so `gen-net-kernel-oracle`
  is unchanged by this BIF; its coverage is the unit + mock tests.
  `dflag_unicode_io/1`'s oracle pins the `true` arm only; the `false`
  arm cannot be oracle-covered against modern OTP peers (DFLAG_UNICODE_IO
  is in the default flag set).
- **Round-trip property tests** (`tests/proptest_round_trip.rs`): 6
  proptest cases (256 each) covering the six query / ticktime / allow BIF
  decoders:
  `nodename` (Named/Ignored), `get_net_ticktime` (Seconds/ChangingTo/
  Ignored), `allowed` (Open/Restricted/Ignored), `get_state`
  (both the `#{started => no}` single-key path and the full four-key
  started map path), `set_net_ticktime` (Unchanged/ChangeInitiated/
  OngoingChangeTo/Ignored), and `allow` (Allowed/Rejected/Ignored).
  Exercises the map-key dispatch in `get_state` and the
  `ongoing_change_to` tuple path in both `get_net_ticktime` and
  `set_net_ticktime`. `setopts/2`'s round-trip (`ok` / `{error, Reason}` /
  `ignored`) is covered by the encoding + decoding unit tests rather than a
  proptest case.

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
3. **`setopts/2` typed inet-option surface (resolved).** Previously
   deferred for want of a typed `inet:socket_setopt()` model; the
   layer-3 `erly-inet-opts` crate (`InetOpt`, `opts_to_term`) now provides
   it, and `setopts/2` is implemented. The remaining gap is oracle /
   real-OTP coverage, which needs a second connected peer -- the same
   2-node-dist blocker as `connect_node` / `disconnect` (question 4);
   encode/decode is covered by unit + mock tests.
4. **`connect_node/1` / `disconnect/1` multi-node oracle.** Both need a
   three-node oracle topology (controller + RPC target + a distinct third
   peer) that the current single/two-peer probe does not provision. If a
   future arc adds multi-node oracle infrastructure (e.g. for
   `erly-cluster`), these become revisitable; see the Deferred entry
   above.

## Notes on design choices

- **No zero-arg helpers for the query BIFs.** The four query BIFs are
  zero-argument; their encoders take no parameters and directly return
  an `RpcEnvelope`. No helper constructors are needed (contrast with
  `erly-supervisor`'s `sup_local` / `sup_pid`). The three mutation
  encoders (`encode_set_net_ticktime_call`, `encode_allow_call`,
  `encode_setopts_call`) take typed arguments since the underlying BIFs are
  not zero-arity; `setopts` draws its `&[InetOpt]` argument from the
  layer-3 `erly-inet-opts` model rather than a raw `Vec<Term>`.
- **`set_net_ticktime` always encodes the arity-2 form.** OTP's
  `set_net_ticktime/1` is a local-only convenience that expands to
  `set_net_ticktime/2` with `?DEFAULT_TRANSITION_PERIOD` (60,
  `net_kernel.erl` line 98) baked in at the *calling* node before the
  RPC is made. Since this codec always drives the call over RPC, there is
  no local-expansion point to replicate; the encoder takes both
  arguments explicitly and a caller wanting `/1` semantics passes `60`.
- **`allow` and `set_net_ticktime` oracle scenarios never risk breaking
  the probe's own connection.** `set_net_ticktime` scenarios only ever
  *increase* the tick time (60 -> 65 -> 70); OTP's own doc notes a
  decrease is deferred to the end of the transition period specifically
  to avoid premature disconnects, so an increase-only policy sidesteps
  that risk category entirely for a short-lived probe. `allow` scenarios
  that need the `ok` reply use the empty-list no-op form rather than a
  real node atom, since a real allow-list entry is a one-way mutation for
  the peer's lifetime (OTP doc lines 253-257) that could interfere with
  later scenarios needing fresh connections to the same peer.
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
