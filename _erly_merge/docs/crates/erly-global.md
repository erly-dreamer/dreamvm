# erly-global

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
the `global` module has been part of kernel since the earliest
supported BEAM, so no version asymmetry within our range)

## What this crate is

The sans-io codec for the query and mutation surface of the OTP
`global` name-registration module:

- `global:registered_names/0` -- list of all globally-registered
  names in the cluster.
- `global:whereis_name/1` -- the pid currently registered under a
  given name, or `undefined`.
- `global:register_name/2` -- associates a name with a pid
  cluster-wide (`yes`/`no`).
- `global:unregister_name/1` -- removes a name (always `ok`).
- `global:re_register_name/2` -- atomically re-associates a name
  with a (possibly different) pid (always `yes`).
- `global:set_lock/1,2,3` -- acquires a cluster-wide lock identified
  by `{ResourceId, LockRequesterId}` (`boolean()`). Arity 3 accepts
  finite or infinite retries.
- `global:del_lock/1,2` -- releases the lock (always `true`).
- `global:sync/0,1` -- synchronizes global state with every connected
  node or an explicit node subset (`ok | {error, Reason}`).
- `global:disconnect/0` -- disconnects every node known to the peer's
  global name server and returns the disconnected node names.
- `global:info/0` -- returns OTP's undocumented private state record,
  preserved as an opaque `Term`.

This crate owns the wire encoders, the reply decoders, the typed
reply shapes, and the codec error type. Pure functions over
`erly_etf::Term`; no I/O, no connection management, no
`Adapter`.

`register_name/2` and `re_register_name/2` use OTP's default
conflict-resolution fun internally (`fun random_exit_name/3`,
executed on the *peer* node) -- no fun crosses the RPC wire, so
both are legitimately callable over RPC even though the 3-arity
forms (explicit `Resolve` fun) are out of domain. See *Out of
scope*.

Two caller profiles compose against this surface:

- **Blocking**: `erly-global-blocking::GlobalClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives
  the RPC round trip, and feeds the reply through these
  decoders. Tool builders that want a synchronous client use
  that crate.
- **Sans-io**: `erly-cluster` may delegate to these encoders +
  a `ReplyParser` wrapped around these decoders when its session
  earns global-name verbs. Not wired at v0.1 -- the codec ships
  ready for that delegation when cluster's surface widens.

ADR 0017 is the sans-io / -live split this crate follows: each
live-node BIF-query wrapper ships as a codec at layer 4 + a
live client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/global.erl`:
  - `whereis_name/1` spec lines 380-383 (`-doc` block at 376-379)
  - `registered_names/0` spec lines 531-532
  - `register_name/2` spec lines 399-402; `register_name/3` spec
    lines 448-451 (out of domain, explicit `Resolve` fun)
  - `unregister_name/1` spec lines 485-486
  - `re_register_name/2` spec lines 503-506; `re_register_name/3`
    spec lines 515-518 (out of domain, explicit `Resolve` fun)
  - `set_lock/1` spec lines 580-582; `set_lock/2` spec lines
    588-591; `set_lock/3` explicit `Retries` spec and implementation
    lines 626-648
  - `del_lock/1` spec lines 652-653; `del_lock/2` spec lines
    658-660
  - `sync/0` spec and implementation lines 327-344; undocumented
    `sync/1` lines 346-354
  - `info/0` lines 711-713 and its private-state reply in
    `handle_call/3` lines 1103-1104
  - `disconnect/0` documentation, spec, and implementation lines
    715-764
  - `id()` lock-identity type, line 577
  - `register_name_external/2,3` marked `-doc false` lines 552, 556;
    `unregister_name_external/1` marked `-doc false` line 572
  - Public export list lines 131-140
- `~/github/erlang/otp/lib/kernel/doc/references/global.md` --
  canonical module documentation.

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF.
pub fn encode_registered_names_call() -> RpcEnvelope;
pub fn encode_whereis_name_call(name: Term) -> RpcEnvelope;
pub fn encode_register_name_call(name: Term, pid: Pid) -> RpcEnvelope;
pub fn encode_unregister_name_call(name: Term) -> RpcEnvelope;
pub fn encode_re_register_name_call(name: Term, pid: Pid) -> RpcEnvelope;
pub fn encode_set_lock_call(id: LockId) -> RpcEnvelope;
pub fn encode_set_lock_nodes_call(id: LockId, nodes: Vec<NodeName>) -> RpcEnvelope;
pub fn encode_set_lock_retries_call(
    id: LockId,
    nodes: Vec<NodeName>,
    retries: LockRetries,
) -> RpcEnvelope;
pub fn encode_del_lock_call(id: LockId) -> RpcEnvelope;
pub fn encode_del_lock_nodes_call(id: LockId, nodes: Vec<NodeName>) -> RpcEnvelope;
pub fn encode_sync_call() -> RpcEnvelope;
pub fn encode_sync_nodes_call(nodes: Vec<NodeName>) -> RpcEnvelope;
pub fn encode_disconnect_call() -> RpcEnvelope;
pub fn encode_info_call() -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

pub struct LockId {
    pub resource_id: Term,
    pub requester_id: Term,
}

pub enum LockRetries {
    Finite(u64),
    Infinity,
}

// Decoders -- one per reply shape.
pub fn parse_registered_names_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Term>, GlobalError>;

pub fn parse_whereis_name_reply(
    term: Term, call: &'static str,
) -> Result<Option<Pid>, GlobalError>;

pub fn parse_register_name_reply(
    term: Term, call: &'static str,
) -> Result<bool, GlobalError>;

pub fn parse_unregister_name_reply(
    term: Term, call: &'static str,
) -> Result<(), GlobalError>;

pub fn parse_re_register_name_reply(
    term: Term, call: &'static str,
) -> Result<(), GlobalError>;

pub fn parse_set_lock_reply(
    term: Term, call: &'static str,
) -> Result<bool, GlobalError>;

pub fn parse_del_lock_reply(
    term: Term, call: &'static str,
) -> Result<(), GlobalError>;

pub fn parse_sync_reply(
    term: Term, call: &'static str,
) -> Result<(), GlobalError>;

pub fn parse_disconnect_reply(
    term: Term, call: &'static str,
) -> Result<Vec<NodeName>, GlobalError>;

pub fn parse_info_reply(
    term: Term, call: &'static str,
) -> Result<Term, GlobalError>;

// Typed RpcCall request structs (implementing `erly_rpc::RpcCall`).
pub struct RegisteredNames;
pub struct WhereisName { pub name: Term }
pub struct RegisterName { pub name: Term, pub pid: Pid }
pub struct UnregisterName { pub name: Term }
pub struct ReRegisterName { pub name: Term, pub pid: Pid }
pub struct SetLock { pub id: LockId }
pub struct SetLockNodes { pub id: LockId, pub nodes: Vec<NodeName> }
pub struct SetLockRetries { pub id: LockId, pub nodes: Vec<NodeName>, pub retries: LockRetries }
pub struct DelLock { pub id: LockId }
pub struct DelLockNodes { pub id: LockId, pub nodes: Vec<NodeName> }
pub struct Sync;
pub struct SyncNodes { pub nodes: Vec<NodeName> }
pub struct Disconnect;
pub struct Info;
```

### Name representation

`Name :: term()` per the OTP type definition. Names are
arbitrary Erlang terms -- usually atoms or tuples in practice,
but any term is legal. Encoders take `Term` directly; the
`registered_names` decoder returns `Vec<Term>`.

Closed-typing names as `Atom` here would reject the long tail
(global-registered names keyed by tuples, e.g. `{shard, 17}`);
an open `Name` enum adds bookkeeping over plain `Term` with no
caller that wants the discrimination yet.

### Error type

```text
pub enum GlobalError {
    BadRpc { call: &'static str, reason: Box<Term> },
    SyncFailed { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
}
```

The blocking wrapping (`erly-global-blocking::GlobalClientError`)
re-surfaces both variants verbatim and adds five blocking-only
variants (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
`ZeroCreation`).
`From<GlobalError> for GlobalClientError` lets blocking methods
`?`-propagate.

`BadRpc` fires first, before shape-checking begins, whenever the
reply carries a `{badrpc, Reason}` envelope. OTP's `rpc:call/4`
wraps remote crashes and nodedown failures in this shape at
`rpc.erl::rpcify_exception/1` lines 540-563. The `reason` field
preserves the owned reason term verbatim so callers can distinguish
`nodedown` from `{'EXIT', system_limit}` and other crash shapes.

`SyncFailed` preserves the `Reason` from `{error, Reason}` returned
by `sync/0,1`. OTP 29.0.5 documents the only `sync/0` reason as
`{"global_groups definition error", Error}`; the decoder does not
freeze that nested term into a Rust enum.

`UnexpectedReply` fires when the reply is neither a list (for
`registered_names`) nor a `pid()` / `undefined` (for
`whereis_name`). The full term is preserved in the error so
callers can diagnose without re-issuing the call.

The former `RpcEncode` variant is gone: `Rpc::new` is
infallible (`LocalCaller::creation` is `NonZeroU32`; ADR 0012),
so the encode path cannot fail.

Every mutation decoder reuses these same two variants -- no new
error variants were added for `register_name`, `unregister_name`,
`re_register_name`, `set_lock`, or `del_lock`. Each decoder's
success shape is either a `bool` (`register_name`, `set_lock`) or
`()` for an always-single-atom reply (`unregister_name`,
`re_register_name`, `del_lock`); a reply outside that shape is
`UnexpectedReply`, same as the query decoders.

The earlier draft of this doc also listed a `DecodePid`
variant carrying a `TermDescription`. That variant was
speculative -- the OTP wire shape returns a bare `pid()` or
the atom `undefined`, both already handled by the explicit
arms in `parse_whereis_name_reply`; anything else is
`UnexpectedReply` with the full term attached. Speculative
defence against hypothetical future OTP drift is exactly
the kind of pre-1.0 dead-variant the simplicity discipline
deletes. Dropped before ship.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same
   input always produces same output. No interior mutability,
   no I/O, no `Adapter` state.
2. **`undefined` is `Ok(None)`, not an error.** OTP's
   `whereis_name` returns the literal atom `undefined` when
   the name is not registered. The decoder translates to
   `Ok(None)`; it does not surface `undefined` as a decode
   error.
3. **Name terms preserved verbatim.** `parse_registered_names_reply`
   returns `Vec<Term>` without any normalisation -- atoms stay
   atoms, tuples stay tuples, etc.
4. **Order is whatever OTP returns.** `global:registered_names/0`
   is backed by an ETS `select` (`global.erl` line 534-535);
   ETS table-scan order is unspecified. Callers that need a
   stable ordering sort at the call site.
5. **`register_name/2` and `re_register_name/2` never send a
   fun.** Both use OTP's default conflict-resolution fun
   (`fun random_exit_name/3`) internally, resolved and executed
   entirely on the *peer* node -- the encoder never puts a
   `Term::Fun` (or anything resembling one) on the wire. This is
   what makes the 2-arity forms legitimately RPC-callable while
   the 3-arity forms (explicit `Resolve` fun, chosen by the
   *caller*) are not: a caller-supplied Rust closure cannot be
   serialised as an Erlang fun and shipped across the dist
   channel.
6. **`unregister_name/1`, `re_register_name/2`, and `del_lock/1,2`
   always succeed.** Their OTP return types are single literal
   atoms (`ok`, `yes`, `true` respectively), not `boolean()` or a
   variant set -- the decoders reject any other atom as
   `UnexpectedReply` rather than silently accepting drift.
7. **Lock retry policy is explicit when bounded acquisition matters.**
   Both arities default `Retries` to `infinity`
   (`global.erl::set_lock/1,2`), so those convenience calls can block
   until acquisition or peer failure. `set_lock/3` accepts
   `LockRetries::Finite(0)` for one immediate attempt, a positive
   finite retry bound, or `LockRetries::Infinity`. Finite values use
   the full `u64` range and encode as ETF bignums above `i32::MAX`.
   The decoder honours both `true` and `false`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeName`, `Pid` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Blocking drive loop.** `GlobalClient`, `connect`, `peer`, `close`,
  and the four blocking-only error variants live in
  `erly-global-blocking`. ADR 0017 split that surface out so the
  sans-io property is preserved by construction.
- **`register_name/3` and `re_register_name/3`.** Take an
  explicit `Resolve :: method()` fun chosen by the *caller*
  (`register_name/3` spec lines 448-451; `re_register_name/3`
  spec lines 515-518). *Engineering reason:* serialising a Rust
  closure as an Erlang fun across the dist channel is not
  supported (same barrier as `trans/2,3,4` below and as
  `erly-anchor`'s streaming-cleanup deferral). The 2-arity forms
  (OTP's default resolver, resolved peer-side) are shipped
  instead -- see *What this crate is*.
- **`register_name_external/2,3` and `unregister_name_external/1`.**
  Marked `-doc false` (`global.erl` lines 552, 556, 572) --
  undocumented internal API for registering names on behalf of
  non-Erlang C-nodes that have no `global_name_server` of their
  own (the surrounding comment block describes the external-node
  bookkeeping this exists for). *Engineering reason:* the
  facility's entire purpose is representing a peer that is not a
  BEAM node running our dist protocol, which is outside this
  toolbox's "talk to a live BEAM node over dist" domain -- same
  non-BEAM peer class of exclusion, plus the `-doc false` signal
  that OTP itself does not consider this public API.
- **`trans/2,3,4`.** Transaction primitive that takes a `fun()`
  argument. *Engineering reason:* serialising a Rust closure as
  an Erlang fun across the dist channel is not supported (same
  barrier as `erly-anchor`'s streaming-cleanup deferral). Deferred
  with a concrete engineering blocker.
- **`send/2`.** Sends a message to a globally-registered pid;
  has side effects on the remote process. Message injection is
  a different I/O model than the BIF-call envelopes this codec
  wraps (fire-and-forget vs RPC reply). Out of domain; the
  equivalent can be built by combining `whereis_name` +
  low-level `dist` message injection.
- **Global server lifecycle.** `start/0`, `start_link/0`, and
  `stop/0` control OTP's locally supervised `global_name_server`.
  Remote callers must not replace kernel's supervision lifecycle.
- **Conflict-resolution callbacks.** `random_exit_name/3`,
  `random_notify_name/3`, `notify_all_name/3` are functions
  registered as conflict-resolution callbacks during
  `register_name/3`; they are not point queries themselves.
- **`global_group` and `global_search`.** Sibling modules
  outside `global`'s own surface. Out of domain here; would
  warrant their own crate if built.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule. Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **Batch `whereis_name` over a list of names.** A
  `whereis_many([Name1, Name2, ...])` shape would amortise RPC
  round-trip cost for tools that look up dozens of names at a
  time. *Engineering reason:* OTP exposes no batched
  `whereis_name` BIF; emulating one would compose at the
  blocking-client tier (multiple `whereis_name` calls overlapped
  through a single adapter), not the codec tier. Speculative
  ergonomics for v0.1; the per-call path is available.

## Definition of done for v0.1

- All encoders return correctly-shaped `RpcEnvelope`s per
  the OTP source citations above.
- All reply decoders implemented.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`), including the lock-id tuple shape and
  the `Nodes` list encoding (non-empty and empty -> `Nil`) for
  lock and synchronization options.
- Decoder unit tests cover happy + malformed + `BadRpc` paths
  (`tests/decoding.rs`), including the `undefined`-atom
  `whereis_name` path and the always-single-atom mutation
  replies (`unregister_name`, `re_register_name`, `del_lock`)
  rejecting any atom other than their one legal reply. Sync
  errors, malformed disconnect lists, invalid node names, and
  opaque info terms are covered explicitly.
- Differential oracle (ADR 0008 + ADR 0017): committed at
  `crates/erly-global/tests/fixtures/global_oracle.toml`,
  generated by `cargo xtask gen-global-oracle`. The probe starts
  one real OTP peer via `peer`, registers four names with distinct
  term shapes (two atoms, one tuple, one integer) via
  `global:register_name/2`, spawns a fresh peer-local pid per
  mutation scenario, and captures 12 scenarios covering all
  distinct decoder branches (`Vec<Term>` non-empty list for
  `registered_names`; `Some(Pid)` for present atom/tuple/integer
  names; `None` for the `undefined` sentinel;
  `register_name` `true`/`false`; `unregister_name`,
  `re_register_name`, `del_lock` always-atom replies; `set_lock`
  `true` uncontested). Oracle test at
  `crates/erly-global/tests/oracle.rs`, runs by default.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` per ADR 0009 (no
  `erly-erldist` dep -- the sans-io codec does not need it).
- All five workspace gates green.
- Scope-doc Status set to `ready` (Release: v0.1); roadmap
  at-a-glance row reflects the post-split pair and ADR 0017
  reference.

## Trust model

Per-format crate tier. The decoders trust their input is the
bytes of a real OTP reply (delivered by an authenticated peer,
via a verified-cookie dist channel). Malformed bytes surface
as `GlobalError::UnexpectedReply`, not panics. No DoS hardening, no adversarial-input
expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of
  work each; live callers serialise many calls per session
  but the BIF round-trip dominates total cost.
  `registered_names` on a busy cluster returns a list of all
  globally-registered names; decoding cost stays linear in
  the wire size. Lock encoders consume `LockId` and move its
  arbitrary term fields into the wire tuple without deep clones.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of `global` queries per
  second or a single `registered_names` against a cluster
  with tens of thousands of global names.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`):
  construct reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape,
  including a `BadRpc`-detection test per decoder. Sans-io; no
  `Adapter`, no `GlobalClient`.
- **Unit tests of encoders** (`tests/encoding.rs`): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly, including the lock-id 2-tuple shape and the
  `Nodes` list encoding. Sans-io.
- **Unit tests of `LockId`** (`src/types.rs`, 2 tests): the
  `{ResourceId, LockRequesterId}` tuple encoding and `Clone`/`Eq`.
- **Blocking-driven invariants** (in `erly-global-blocking::
  tests::lifecycle` / `reply_unwrapping`): mock-adapter tests
  cover lifecycle invariants and reply-shape envelopes for
  each BIF, query and mutation alike.
- **Real-OTP integration** (in `erly-global-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. The realotp test registers a known name globally,
  queries `whereis_name` and `registered_names`, then drives the
  mutation round trip: `unregister_name` the boot-registered
  name, `register_name` it fresh under a new name (`true`),
  `register_name` again on the now-taken name (`false`),
  `re_register_name`, `unregister_name` again, and an
  uncontested `set_lock`/`del_lock` pair. It also invokes
  `sync/0`, empty-node `sync/1`, and `info/0`; `disconnect/0`
  remains mock-driven because its intended effect is to tear
  down live topology. The `-blocking` crate
  inherits oracle discipline per ADR 0016 (adapter-crate
  carve-out).
- **Differential oracle** (`tests/oracle.rs`, 1 test): decodes the
  committed `global_oracle.toml` bytes via erly-etf, feeds each
  entry through the matching `parse_*_reply` function, and
  asserts typed shape. Pid identity assertions are self-consistent
  against the captured bytes (not byte-equal across
  regenerations). Runs by default; no live OTP required at test
  time.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`,
  3 tests):
  proptest generators for arbitrary name-term lists
  (`registered_names`) and arbitrary `Pid`/`undefined` values
  (`whereis_name`); assert that `build_term(x) |> parse_*_reply`
  recovers `x` unchanged. Covers the full legal input space, not
  just the hand-curated unit-test cases. Scoped to the two query
  decoders (pre-existing); the mutation decoders' reply space is
  small enough (a handful of fixed atoms) that the hand-curated
  unit tests in `tests/decoding.rs` already cover it exhaustively.
- **Inline error tests** (`src/error.rs`):
  `GlobalError` display and derive correctness.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync`
(pure functions). `!Send + Sync` constraints belong to the
live client. Sans-io per ADR 0002 -- this crate is
foundation-tier for the `global` codec.

## Open questions

1. **Reverse lookup (pid -> name).** `global`'s internal ETS
   table `global_pid_names` carries the reverse mapping, but
   there is no public BIF exposing it. A reverse-lookup
   helper would require either a non-public ETS read or
   re-deriving from `registered_names + whereis_name`, both
   of which are out of scope here.
2. **Cluster delegation.** `erly-cluster` does not currently
   expose `global` verbs; the codec ships ready for that
   delegation when cluster's surface widens.

## Notes on design choices

- **`Name = Term`, not `Name = Atom`.** Per the OTP type
  definition `Name :: term()`. Closed-typing as `Atom` would
  reject the long tail (names keyed by tuples or integers);
  an open `Name` enum adds bookkeeping over plain `Term`
  with no discrimination benefit.
- **No `erly-erldist` dep.** The sans-io codec needs only
  `erly-symbols`, `erly-etf`, and `erly-rpc`. Same-layer
  DAG over `erly-rpc` per ADR 0009. The live sibling pulls
  in the dist stack.
- **Decoders follow reply contracts.** The two synchronization
  arities intentionally share `parse_sync_reply` because OTP gives
  them the same `ok | {error, Reason}` contract. Other operations
  retain dedicated parsers for their list, pid-or-undefined,
  always-atom, boolean, node-list, and opaque-term contracts.
- **`register_name` returns a plain `bool`, not an outcome
  enum.** Unlike `erly-pg`'s `LeaveOutcome` (which names two
  distinct atoms, `ok`/`not_joined`), `register_name`'s
  `yes`/`no` maps cleanly onto success/failure with no
  additional semantic to name -- `true` reads as "registered"
  without ceremony. `set_lock` follows the same reasoning:
  `true`/`false` is "acquired"/"not acquired", nothing more to
  distinguish.
- **`unregister_name`, `re_register_name`, and `del_lock` decode
  to `()`, not `bool`.** Their OTP return types are single
  literal atoms (`ok`, `yes`, `true`), not `boolean()` -- there
  is no second legal value to distinguish, so `()` on success
  (any other atom is `UnexpectedReply`) matches
  `persistent_term:put/2`'s precedent rather than manufacturing
  a boolean with only one reachable value.
- **`LockId` is a plain struct, not a tuple alias.** `{ResourceId,
  LockRequesterId}` is positional and easy to transpose by
  accident (`LockId::new(requester, resource)` compiles and is
  wrong); named fields (`resource_id`, `requester_id`) make the
  argument order self-documenting at the call site. Matches the
  existing preference for named types over raw tuples in public
  signatures elsewhere in the workspace.
- **`Vec<NodeName>`, not `Vec<Atom>`, for `set_lock`/`del_lock`'s
  `Nodes` argument.** `NodeName` is the workspace's validated
  node-identifier type (`erly-symbols`); encoding accepts it
  directly and moves its canonical `Atom` into the request, so callers
  do not have to know that `node()` is wire-represented as an atom.
  The conversion is infallible and does not revalidate or allocate.
