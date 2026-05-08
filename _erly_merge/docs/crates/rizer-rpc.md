# rizer-rpc

Status: v0.1 ready
Layer: 4 (same-layer DAG above `rizer-erldist` per ADR 0009;
depends on `rizer-symbols`, `rizer-etf`, `rizer-erldist`)

## What this crate is

The OTP `rpc` module's wire shape, as a sans-io state machine
that sits on top of `rizer-erldist`. Encodes a typed
`rpc:call(Node, M, F, A)` or `rpc:cast(Node, M, F, A)` into the
`DistMessage` shape `rizer-erldist` already understands, and
matches inbound `DistEvent` reply messages back to the pending
caller. Owns no sockets, no timers, no runtime; the synchronous
adapter (`rizer-erldist-blocking`, phase 4) is what drives the
underlying connection. Per ADR 0002 this is the third
protocol-crate variant of the foundation cadence, sitting at
the application-protocol tier above the wire-protocol tier.

References: `lib/kernel/src/rpc.erl` (the OTP `rex` server; our
encoded request shape `{call, M, F, A, GroupLeader}` and
`{cast, M, F, A, GroupLeader}` mirror its `handle_call` /
`handle_cast` clauses at lines 173 and 215), `lib/stdlib/src/gen.erl`
(the `gen_server:call` wire shape; the alias-mref tag
`[alias | Mref]` is constructed at line 254 and the
`{Label, From, Request}` envelope is sent at line 262, where
`Label = '$gen_call'`), and `lib/stdlib/src/gen_server.erl` (the
`cast_msg` envelope `{'$gen_cast', Request}` at line 1826).

This crate is the third in the phase-3 sequence and is by far
the smallest. It does not invent any wire shape: it composes
pre-existing `rizer-erldist` `DistMessage` variants (`RegSend`
to the registered atom `rex`, `Send` for the inbound reply) with
ETF tuples that mirror what gen_server-on-OTP would produce. The
crate's value is the typed surface and the alias-matching state
table; the bytes are someone else's problem.

## Scope

A single state machine struct, `Rpc`, that holds per-call
pending state keyed on a synthesised alias-reference. The
state machine has two input verbs (`call`, `cast`) and one
event-handling verb (`on_event`) that consumes
`rizer_erldist::DistEvent`s and surfaces matched replies via
`poll`.

### Entry points

- `pub fn Rpc::new(local: LocalCaller) -> Result<Rpc, RpcEncodeError>`
  -- builds a state machine with a synthesised local caller
  identity. `LocalCaller { node: NodeName, creation: u32 }` is
  what we claim on the wire as the originator pid; both fields
  must match the values negotiated by the underlying
  `Handshake`. The state machine generates fresh pids and
  references off this base; consumers do not pass pids in
  themselves. The `Result` surfaces
  `RpcEncodeError::InvalidLocalCreation` if `creation == 0`
  (the `dist.h` "no creation" sentinel that `rizer-symbols`'
  `Pid` constructor rejects); the validated-constructor shape
  matches the `rizer-symbols` convention. In normal usage
  `creation` comes from the handshake's negotiated value, so
  the `Result` is always `Ok`.
- `pub fn Rpc::call(&mut self, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage)`
  -- synthesises a fresh alias-reference, records pending state
  under it, and returns the `DistMessage::RegSend` ready to feed
  to `Connection::send`. The returned `PendingId` is what the
  consumer polls. The wire shape is:
  - `RegSend { from: SelfPid, to_name: atom("rex"),
    message: {'$gen_call', {SelfPid, [alias | Mref]},
                          {call, M, F, A, SelfPid}} }`
  - The fifth element of the rpc request (`Gleader` in OTP) is
    set to the synthesised caller pid in v0.1; group-leader
    redirection is out of scope (Open question 2).
  - The improper-list tag `[alias | Mref]` is encoded via
    `rizer-etf`'s improper-list path with `Tail = Mref`.
- `pub fn Rpc::cast(&self, module: Atom, function: Atom, args: Term) -> DistMessage`
  -- builds the fire-and-forget cast variant. Same `RegSend`
  envelope, payload `{'$gen_cast', {cast, M, F, A, SelfPid}}`.
  Returns no `PendingId`; the state machine has nothing to
  match.
- `pub fn Rpc::on_event(&mut self, event: &DistEvent) -> Option<PendingId>`
  -- inspects an inbound event from `Connection::feed_bytes`;
  if the event is a `DistEvent::Message(DistMessage::Send {
  to: SelfPid, message: Term })` whose first element is an
  improper list `[alias | Mref]` matching one of our pending
  aliases, transitions that pending to `Ready(Reply)` and
  returns its id. Other event shapes are ignored (returns
  `None`); they belong to the consumer.
- `pub fn Rpc::poll(&mut self, id: PendingId) -> Status`
  -- returns the current status of a pending. `Pending` if the
  alias is unmatched; `Ready(Term)` if a matching reply was
  observed (the entry is removed on read); `Unknown` if the id
  was never registered or has already been polled to completion.

### Identity types

- `LocalCaller { node: NodeName, creation: u32 }` -- the local
  identity the state machine claims on the wire. `node` and
  `creation` must match what the underlying handshake
  negotiated (`HandshakeIdentity::node_name` and
  `HandshakeEvent::HandshakeComplete::peer.creation`'s
  *acceptor-side* counterpart -- the local creation, surfaced
  via a future `Handshake::local_identity()` accessor or
  stored by the consumer alongside the `Connection`).
- `Atom`, `Pid`, `Reference`, `Term` from `rizer-symbols` and
  `rizer-etf`. The state machine constructs `Pid` and
  `Reference` values internally (one Pid per `Rpc`; one
  `Reference` per pending call).
- `DistMessage` from `rizer-erldist`. The state machine's
  outputs are `DistMessage::RegSend` values; its inputs are
  `DistEvent::Message(DistMessage::Send { .. })` values.
  No raw bytes cross the surface; the underlying `Connection`
  is what touches the wire.

### Pending-state shape

```text
Rpc {
    local: LocalCaller,
    self_pid: Pid,            // synthesised once per Rpc
    next_alias_id: u64,       // monotonic; feeds Reference id+serial
    next_pending_id: u64,
    pending: HashMap<PendingId, PendingEntry>,
    alias_index: HashMap<Reference, PendingId>,
}

enum PendingEntry {
    Awaiting { alias: Reference },
    Ready { reply: Term },
}

pub struct PendingId(u64);

pub enum Status {
    Pending,
    Ready(Term),
    Unknown,
}
```

The `self_pid` is synthesised at `Rpc::new` time and reused for
every call. OTP's rex does not monitor the caller pid (the
synchronous reply path uses `From ! {[alias|Mref], Reply}`
directly without monitoring; see `rpc.erl:191` and
`gen.erl:262`), so the pid does not need to correspond to a
real local process. Each call gets a fresh `Reference` (the
alias-mref); the wire surfaces it as a `Reference` ETF term and
we wrap it in an improper list at encode time.

### `Status` semantics

- `Pending` -- the pending was registered and no reply has
  been observed yet.
- `Ready(Term)` -- a reply was matched; the entry is removed
  on read so a second `poll` of the same id returns `Unknown`.
  Consumers that need persistent results store the `Term`
  themselves. A failed remote call surfaces here too, as a
  `Term` matching `{badrpc, _}` (rex's `rpcify_exception` path
  at `rpc.erl:540-563` collapses every remote failure into
  this shape); we do not introduce a typed `Status::BadRpc`
  variant because the discrimination belongs in the consumer's
  reply parser, not the wire-protocol state machine.
- `Unknown` -- the `PendingId` was either never issued or has
  already been polled-and-cleared. We do not distinguish the
  two: the consumer's lifecycle should not produce stale ids.

A `RpcError` is **not** introduced at this layer; the typed
errors live one tier down (`rizer_erldist::DistError` for wire
problems) and one tier up (the adapter's timeout / nodedown
handling). The state machine produces `Pending`-or-`Ready`
plus a small set of internal validation failures that surface
as `Result<(PendingId, DistMessage), RpcEncodeError>` on the
encode path: `RpcEncodeError` covers only "couldn't synthesise
a valid Pid / Reference" (a programmer error if `creation == 0`
slipped past `LocalCaller::new`) and is not expected to fire
in practice.

## Out of scope

- **`rpc:block_call`.** Routes through `gen_server:call` with
  request `{block_call, M, F, A, Gleader}` (rpc.erl:201) and
  blocks the entire rex server while running. Same wire shape
  as `call` modulo the request tag; if a consumer surfaces, an
  additive `Rpc::block_call` lands. v0.1 omits because no
  consumer needs the global-rex-block semantics.
- **`rpc:multicall`, `rpc:sbcast`, `rpc:abcast`,
  `rpc:eval_everywhere`.** Multi-node orchestration. Built
  atop `rpc:call` / `rpc:cast` at a higher layer. v0.1 omits;
  `rizer-cluster` (phase 5) is the natural place for these
  shapes when a consumer earns them.
- **`rpc:server_call`.** Custom server-name plus reply-wrapper
  pattern (rpc.erl:619). Out of scope; it is not used by any
  scheduled consumer.
- **`erpc:call` / `erpc:cast`.** Modern OTP rpc routes through
  `erpc`, which in turn uses the `spawn_request` BIF and a
  separate dist-protocol opcode family (`SPAWN_REQUEST` /
  `SPAWN_REPLY`, `DFLAG_SPAWN`). The `rizer-erldist` v0.1
  scope doc declares the SPAWN family out of scope; this
  crate matches by routing exclusively via the rex `gen_server`
  pattern, which the OTP source still supports as a fallback
  path (`rpc.erl:173-200`). When `DFLAG_SPAWN` lands in
  `rizer-erldist` v0.2, this crate gains an erpc shape
  additively; v0.1's wire posture is the legacy rex path
  precisely so both crates can grow together.
- **Group-leader redirection** (`{send_stdout_to_caller, _}`).
  rpc.erl:180-189 carries a special group-leader form so
  `io:format` output during the remote call streams back to
  the caller. Niche; v0.1 always sets the group-leader slot
  to the synthesised `self_pid`. The remote rex spawns a
  worker whose group leader is set to that pid, but since the
  pid does not correspond to a real local process, any IO
  the remote function attempts surfaces as a swallowed
  message rather than streaming back. Consumers that need
  remote-IO capture wait on a future `Rpc::call_with_gleader`.
- **Timeout enforcement.** The state machine has no clock.
  `rpc:call(N, M, F, A, Timeout)` is implemented in OTP by
  `do_srv_call` at rpc.erl:565-585, which uses
  `gen_server:call/3`'s built-in timeout. Our equivalent
  lives in the adapter: a deadline wheel that, when expired,
  removes the pending entry and signals the consumer.
  Documented here so the adapter scope doc cross-references
  it.
- **Nodedown signalling.** Inbound `DistEvent::BadFrame` or a
  `Closed` from the underlying handshake means the rex peer
  is gone; the state machine has no opinion on what to do
  with outstanding pendings. The adapter watches the
  connection's lifecycle and is what flushes pendings on
  nodedown. v0.1 surfaces nothing for this; a future
  `Rpc::on_disconnect()` lands when the adapter's surface
  is designed.
- **Salsa, async, logging.** Per ADRs 0002 and 0003 the
  state machine stays sans-io and `Send + Sync + 'static`.

## Definition of done for v0.1

- Every entry-point signature in Scope (`Rpc::new`, `call`,
  `cast`, `on_event`, `poll`) and every type in Identity types
  / Pending-state shape exists with the documented signature.
  No `panic!` on user input; no `unwrap` outside tests.
- Wire-shape parity with what OTP's `rpc:call` / `rpc:cast`
  emit:
  - Outbound `call`: `RegSend { from: self_pid, to_name:
    atom("rex"), message: {'$gen_call', {self_pid,
    [alias | Mref]}, {call, M, F, A, self_pid}} }`.
  - Outbound `cast`: `RegSend { from: self_pid, to_name:
    atom("rex"), message: {'$gen_cast', {cast, M, F, A,
    self_pid}} }`.
  - Inbound match: a `Send { to: self_pid, message:
    {[alias | Mref], Reply} }` where `Mref` matches a
    pending alias.
- Captured byte-stream fixtures committed under
  `crates/rizer-rpc/tests/fixtures/`: 5 entries in
  `rpc_oracle.toml` covering four `rpc:call` shapes (atom-
  args + empty-list, small-integer arg, nested-list arg,
  charlist arg) and one `rpc:cast`. The probe captures only
  the *encode* side -- the fake-node acceptor never sends a
  reply -- because the reply-parsing path is exercised by
  unit tests in `rpc_unit.rs` rather than by oracle
  scenarios. Adding a reply-side oracle scenario is
  recorded in Open question 5.
- Differential oracle (per ADR 0008) at
  `crates/rizer-rpc/tests/fixtures/rpc_oracle.toml`,
  generated by `cargo xtask gen-rpc-oracle` driving
  `oracles/rpc/probe.erl`. The probe runs a real OTP node
  paired with a hand-coded TCP listener (mirroring the
  `rizer-erldist` oracle's acceptor harness). The probe
  drives `gen_server:call({rex, FakeNode}, {call, M, F, A,
  Gleader}, T)` directly rather than `rpc:call/4` because
  modern `rpc:call` delegates to `erpc:call` and the
  SPAWN_REQUEST opcode family that is out of scope for
  v0.1; the legacy gen_server-to-rex path is still present
  in OTP 28's source (`rpc.erl:173`).
  For each curated scenario the probe records the byte
  stream and emits an oracle entry carrying:
  - `description`: human-readable scenario label.
  - `wire_to_peer_hex` / `wire_from_peer_hex`: the byte
    buffers in both directions.

  Structural assertions live in the Rust test
  (`tests/rpc_oracle.rs`): replay the `from_peer` bytes
  through `Handshake` + `Connection`, find the REG_SEND to
  rex, walk the gen_call / gen_cast envelope shape, and
  assert the M/F/A in the envelope match the input. A
  separate test rebuilds the same shape via `Rpc::call` /
  `Rpc::cast` and asserts structural equivalence with the
  OTP-captured envelope.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`
  (same-layer DAG above `rizer-erldist` per ADR 0009; depends
  on `rizer-symbols`, `rizer-etf`, `rizer-erldist`).
  All five gates green: `cargo build --workspace`, `cargo
  clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input, no
  `unwrap` in non-test code.
- Scope-doc Status bumped to `v0.1 ready` and the Per-crate
  at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- **Workload split.** Two paths.
  - Encode path: per-call. A long-running cluster monitor
    might pump tens to hundreds of `rpc:call`s per second.
    Per-call budget: under 5 microseconds for the encode of
    a small `Term` arg list, on commodity x86_64 Linux. The
    cost is dominated by `rizer-etf` encode of the request
    tuple plus a single `HashMap::insert`.
  - Match path: per inbound `DistEvent`. The state machine
    inspects every `DistEvent` regardless of whether it is
    an rpc reply; the discrimination is "is this a `Send` to
    `self_pid` whose first message element is an improper
    list `[alias | Mref]`?". Budget: under 1 microsecond per
    non-matching event, under 3 microseconds per matching
    event including the `HashMap::remove`.
- **Allocation posture.** Each call allocates one `Reference`
  (in `rizer-symbols`) plus one `HashMap` entry plus a
  `Vec<u8>` for the encoded `DistMessage` (allocated by
  `Connection::send`, not us). The pending map's capacity
  grows with outstanding calls; consumers hold the
  high-water-mark.
- **Benchmarks.** Deferred for v0.1 per the same posture as
  `rizer-erldist`. Lands in v0.2 alongside `rizer-explorer`
  in phase 5, when a real workload defines the cost model.
  A Criterion target at
  `crates/rizer-rpc/benches/rpc_throughput.rs` would compare
  encode-of-call against decode-of-reply for a thousand-call
  steady-state loop.

## Test strategy

- **Unit tests.** `tests/rpc_unit.rs`. Per-shape encode
  success: hand-construct an `Rpc`, call `Rpc::call(M, F,
  Args)`, decode the produced `DistMessage::RegSend`
  payload as ETF, assert the structural shape matches the
  canonical `{'$gen_call', {Pid, [alias | Ref]}, {call, M,
  F, A, Pid}}`. Same for `cast`.
- **Match-path unit tests.** Hand-construct a `Send` event
  whose first message element is `[alias | Ref]` matching a
  recorded pending alias; assert `on_event` returns the
  expected `PendingId` and `poll` returns `Ready(Reply)`.
  Negative tests: a `Send` to a different pid is ignored;
  a `Send` to `self_pid` whose first element is not an
  improper list is ignored; an event for a `Reference`
  outside the pending map is ignored.
- **Per-error unit tests.** One test per `RpcEncodeError`
  variant.
- **Captured-bytes real fixtures.** Folded into the
  differential oracle below.
- **Differential oracle (ADR 0008).** `tests/rpc_oracle.rs`
  loads `crates/rizer-rpc/tests/fixtures/rpc_oracle.toml`,
  generated by `cargo xtask gen-rpc-oracle`. The oracle
  generator re-uses the `rizer-erldist` oracle's
  TCP-listener harness pattern: spin up a real OTP node via
  `mise.toml`-pinned OTP, drive it through the handshake
  via the rizer-erldist state machine on a hand-coded
  listener, then send the curated rex request, capture the
  reply bytes, and emit oracle entries.

  Curated scenarios (each pinned to a behavioural question;
  see `oracles/rpc/inputs.toml` for the per-entry rationale):
  - `rpc:call(Node, erlang, node, [])` -- minimal call shape
    (atom args, empty list).
  - `rpc:call(Node, erlang, abs, [-7])` -- small-integer arg
    round-trip.
  - `rpc:call(Node, lists, sum, [[1, 2, 3]])` -- nested-list
    arg shape.
  - `rpc:call(Node, lists, reverse, "abc")` -- charlist
    (`[97, 98, 99]`) arg shape.
  - `rpc:cast(Node, erlang, garbage_collect, [])` -- 2-tuple
    `$gen_cast` envelope (no From slot, no alias-mref tag).

  The oracle pins the *encode* side only -- it captures the
  bytes OTP emits when running these calls and asserts our
  state machine decodes them cleanly into the same
  structural envelope. The *match* side
  (`Rpc::on_event` consuming an inbound reply) is unit-test
  coverage in `tests/rpc_unit.rs`; promoting it to an oracle
  scenario means the probe constructs an inbound `Send` to
  the OTP node carrying `{[alias|Mref], Reply}`, which is
  out-of-scope plumbing for v0.1 (Open question 5).
- **Round-trip property tests.** Deferred for v0.1 per the
  posture documented in `rizer-erldist` and `rizer-epmd`.
  Open question 5.

## Runtime stance

Sans-io per ADR 0002. Pure data + state machine.
`Send + Sync + 'static` value types. Std-only at the
public surface plus `rizer-symbols`, `rizer-etf`, and
`rizer-erldist`. No async, no salsa, no logging. The
blocking adapter (`rizer-erldist-blocking`, phase 4) is
the only crate that reaches for sockets; it owns the
`Rpc::poll` loop's timing, the per-pending deadline wheel,
and the connection's lifecycle.

## Open questions

1. **Group-leader override.** A `Rpc::call_with_gleader(pid:
   Pid, ...)` shape would pass through arbitrary group-leader
   pids for IO-redirecting consumers. Out of scope for v0.1
   (no consumer needs it); lands additively.
2. **Send-all-then-poll batching.** A consumer that fires
   many calls in quick succession could benefit from
   `Rpc::call_batch(&[(M, F, A)])` returning a `Vec<(PendingId,
   DistMessage)>` to minimise `HashMap::insert` and
   per-call allocation overhead. Speculative; lands when a
   real workload (probably `rizer-explorer`'s top-N
   process scan) shows the per-call cost matters.
3. **`Rpc::on_disconnect()` for nodedown handling.** When
   the adapter detects the underlying connection has closed,
   it needs to flush outstanding pendings. The current
   surface has no flushing entry point; the adapter has to
   call `Rpc::poll` for each known pending and discard.
   Adding `Rpc::on_disconnect() -> Vec<PendingId>` (drain
   all pendings, return their ids) lands when the adapter's
   shape is designed in phase 4.
4. **`erpc` integration.** OTP's modern `rpc:call`
   delegates to `erpc:call`, which uses the `spawn_request`
   BIF and the `SPAWN_REQUEST` / `SPAWN_REPLY` dist
   opcodes. v0.1 omits because `rizer-erldist` v0.1 omits
   `DFLAG_SPAWN`. When `DFLAG_SPAWN` lands in
   `rizer-erldist`, this crate gains an `Rpc::erpc_call`
   variant. The two paths coexist in OTP (the rex
   gen_server still handles the `{call, ...}` request
   shape directly when contacted via `gen_server:call`),
   so v0.1's posture is interoperable with all supported
   OTP versions.
5. **Oracle reply-match coverage.** The v0.1 oracle pins
   the encode side only (the bytes OTP emits when calling
   into rex). The match path (`Rpc::on_event` consuming an
   inbound `Send { to: self_pid, message: {[alias|Mref],
   Reply} }`) is unit-test coverage in `rpc_unit.rs`; an
   oracle scenario would require the probe to construct
   and send the reply envelope back, which is plumbing not
   earned at v0.1 since the unit tests already cover the
   shape against hand-built inputs. Lands if a regression
   surfaces that hand-built inputs miss (e.g. an OTP-side
   shape change to the alias-mref encoding).
6. **`{badrpc, _}` and `nodes/0` empty-list scenarios.**
   The earlier scope-doc draft listed these as oracle
   entries; they were dropped from the v0.1 oracle because
   they exercise the *reply-parsing* path, which is unit-
   tested already. A future regeneration that adds a
   reply-side scenario would naturally cover them.

## Notes on design choices

Five load-bearing decisions:

- **Shared `self_pid`, not one fresh pid per call.** Every
  `rpc:call` over Erlang dist needs a "from" pid; OTP gives a
  fresh one per call (the calling Erlang process), and a
  rizer consumer could mirror that by allocating a `Pid` per
  call. v0.1 picks the shared shape: rex's reply path uses
  send-not-monitor (`rpc.erl:191`, `gen.erl:262`), so pid
  uniqueness within a connection is not load-bearing; sharing
  saves one `Pid` allocation per call and one extra entry in
  the alias index. A consumer-visible regression (rex starts
  treating duplicate-from-pid calls differently) would force
  the per-call shape; v0.1 stays simple until that happens.
- **Monotonic `PendingId`, not slot-reused.** v0.1 uses a
  monotonic `u64` so ids never repeat. The alternative (a
  slot-based scheme that reuses cleared ids) would shrink
  memory under heavy churn but invites stale-id confusion.
  We prefer the simpler model and leave reuse for if a
  consumer's high-throughput profile motivates it.
- **`DistMessage` in / `DistEvent` in, not bytes.** The
  state machine's surface deals in `rizer-erldist` types,
  not bytes. The encode path returns `DistMessage` for the
  consumer to feed to `Connection::send`; the match path
  takes `&DistEvent` rather than re-parsing bytes. This
  lets `rizer-erldist` own all wire concerns (framing,
  PASS_THROUGH headers, control-tuple shape) and lets
  `rizer-rpc` focus on the application-protocol shape on
  top. The cost is that consumers must wire up the
  underlying `Connection` themselves; the benefit is no
  duplicated framing logic.
- **Synthesised local pid, not consumer-supplied.** Every
  `rpc:call` over Erlang dist needs a "from" pid. Real
  callers have one because they are a real Erlang process;
  we are not. The state machine fabricates a `Pid` once at
  `Rpc::new` time, valid by `rizer-symbols`'s
  construction rules, on the local node. This fabricated
  pid never receives a real local process's mail, but the
  rex server only ever sends to it, never monitors it, so
  the lie is safe. Documented here so a future contributor
  reading the OTP-side `gen_server:reply` path does not
  expect us to be a real process.
- **Polling, not callbacks.** The surface is poll-driven
  (`Rpc::poll(id) -> Status`) rather than
  callback-driven (`Rpc::call(M, F, A, fn(Reply))`).
  Callbacks would bind the state machine's lifetime to a
  closure, contradicting `Send + Sync + 'static`. Polling
  composes with any adapter shape -- blocking, async,
  evented -- without forcing the state machine to know
  which.

## Notes on shape

The public API is designed against `lib/kernel/src/rpc.erl`
and `lib/stdlib/src/gen.erl` as the canonical references. The
typed `Rpc` / `LocalCaller` / `PendingId` / `Status` shapes are
this crate's choices; the wire-format claims (request
envelope, alias-mref tag, reply envelope) are verbatim from
the OTP source.
