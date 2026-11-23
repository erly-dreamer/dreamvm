# erly-pg

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
the `pg` module itself is OTP-23+, so no older-version asymmetry
within our supported range)

## What this crate is

The sans-io codec for the OTP `pg` process-groups module -- both
the query surface and the two membership mutations:

- `pg:which_groups/0,1` -- list of groups known to the scope
  (may include transiently-empty groups in multi-node clusters;
  see Behavioural guarantees item 2).
- `pg:get_members/1,2` -- list of pids in a group (across the
  cluster, per the scope's overlay view).
- `pg:get_local_members/1,2` -- list of pids in a group running
  on the peer node specifically.
- `pg:join/2,3` -- add pids to a group; returns `ok`.
- `pg:leave/2,3` -- remove pids from a group; returns
  `ok | not_joined` (modelled as `LeaveOutcome`). Both `join` and
  `leave` require the pids to be **local to the node running the
  scope** (OTP's `ensure_local`); over RPC that means the peer
  node. A non-local pid surfaces as `BadRpc` carrying a
  `{nolocal, _}` reason.

The arity-0 and arity-1 forms differ only in the default-scope
shortcut on the BEAM side (default scope atom is `pg`). This
crate always encodes the explicit `(Scope, ...)` form and
exposes a `default_scope()` helper for the atom `pg`; the
no-scope shortcut adds no expressive power on the wire.

This crate owns the wire encoders, the reply decoders, the
typed reply shapes, and the codec error type. Pure functions
over `erly_etf::Term`; no I/O, no connection management, no
`Adapter`.

Two caller profiles compose against this surface:

- **Blocking**: `erly-pg-blocking::PgClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives
  the RPC round trip, and feeds the reply through these
  decoders. Tool builders that want a synchronous client use
  that crate.
- **Sans-io**: `erly-cluster` may delegate to these encoders +
  a `ReplyParser` wrapped around these decoders when the
  cluster session earns process-groups verbs. Tool builders
  that need to multiplex RPC with other dist traffic use that
  path. Not wired at v0.1 -- the codec ships ready for that
  delegation when cluster's surface widens.

ADR 0017 is the sans-io / -blocking split this crate follows: each
live-node BIF-query wrapper ships as a codec at layer 4 + a
blocking client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/pg.erl`:
  - `which_groups/0,1` spec lines 403-413
  - `get_members/1,2` spec lines 357-375
  - `get_local_members/1,2` spec lines 380-398
  - `join/2,3` spec lines 224-238 (returns `ok`)
  - `leave/2,3` spec lines 246-267 (returns `ok | not_joined`)
  - `ensure_local/1` lines 657-669 (raises `{nolocal, _}` for a
    non-local pid)
  - Group / scope type definitions lines 167-169
  - Default scope macro line 180 (`?DEFAULT_SCOPE` = `?MODULE`)
- `~/github/erlang/otp/lib/kernel/doc/references/pg.md` --
  canonical module documentation.

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF. Each returns an RpcEnvelope that the
// caller hands to erly_rpc::Rpc::call. Scope is always
// supplied explicitly; the default is exposed as default_scope().
pub fn encode_which_groups_call(scope: Atom) -> RpcEnvelope;
pub fn encode_get_members_call(scope: Atom, group: Term) -> RpcEnvelope;
pub fn encode_get_local_members_call(scope: Atom, group: Term) -> RpcEnvelope;
pub fn encode_join_call(
    scope: Atom,
    group: Term,
    pids: impl IntoIterator<Item = Pid>,
) -> RpcEnvelope;
pub fn encode_leave_call(
    scope: Atom,
    group: Term,
    pids: impl IntoIterator<Item = Pid>,
) -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed reply shape for leave/2,3.
pub enum LeaveOutcome {
    Left,        // ok -- at least one pid was a member and was removed
    NotJoined,   // not_joined -- none of the pids were members
}

// Decoders -- one per reply shape.
pub fn parse_which_groups_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Term>, PgError>;

pub fn parse_get_members_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Pid>, PgError>;

// `get_local_members` shares the wire shape with `get_members`;
// the same decoder serves both. The crate re-exports it under
// a discoverable name and the encoder distinguishes the call
// at the wire level.
pub use parse_get_members_reply as parse_get_local_members_reply;

pub fn parse_join_reply(
    term: Term, call: &'static str,
) -> Result<(), PgError>;

pub fn parse_leave_reply(
    term: Term, call: &'static str,
) -> Result<LeaveOutcome, PgError>;

// The default-scope atom. `Atom::from_utf8("pg")` is the
// statically-known scope name; this helper centralises it.
pub fn default_scope() -> Atom;

// Typed RpcCall request structs (implementing `erly_rpc::RpcCall`).
pub struct WhichGroups { pub scope: Atom }
pub struct GetMembers { pub scope: Atom, pub group: Term }
pub struct GetLocalMembers { pub scope: Atom, pub group: Term }
pub struct Join<I> { pub scope: Atom, pub group: Term, pub pids: I }
pub struct Leave<I> { pub scope: Atom, pub group: Term, pub pids: I }
```

### Group representation

`group() :: term()` per the OTP type definition. Groups are
arbitrary Erlang terms -- usually atoms in practice, but any
term is legal (tuples, integers, binaries). Encoders take
`Term` directly so the caller is not lossy about non-atom
groups; decoders return `Vec<Term>` from `which_groups`.

Callers that statically know their groups are atoms can call
`Term::Atom(...)` at the call site without an intermediate
type. Closed-typing groups as `Atom` here would force atoms-
only callers and reject the long tail; an open `Group` enum
adds no value over `Term`.

### `join/2,3` and `leave/2,3` -- the node-local pid requirement

`join` adds pids to a group and returns `ok`; `leave` removes them
and returns `ok | not_joined` (`not_joined` only when *every* given
pid was already absent, per `pg.erl::leave/3` lines 258-267). The
decoder maps `leave`'s two outcomes to `LeaveOutcome::{Left,
NotJoined}` -- both are success, not errors.

Both take `pid() | [pid()]`; this codec always encodes a proper
**list** of pids. The iterator consumes owned pids directly into
the ETF list, and a single pid can use `std::iter::once(pid)`
without an intermediate vector. OTP treats the resulting one-item
list identically via its internal `to_list`.

**The pids must be local to the node running the scope.** OTP's
`ensure_local` (`pg.erl` lines 657-669) raises `error({nolocal,
Pid})` for any pid whose `node(Pid)` is not the scope node. Driven
over RPC, that means the pids must live on the **peer** node; a
non-local pid surfaces as a `{badrpc, {'EXIT', {{nolocal, _}, _}}}`
envelope, decoded as `PgError::BadRpc`. This is intrinsic to `pg`
(group membership is registered from the member's own node), not a
limitation of this codec. Callers typically pass a pid obtained
from the peer itself (e.g. from `get_members`, or a peer-side
spawn).

### Error type

```text
pub enum PgError {
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeMember {
        call: &'static str,
        got: TermDescription,
    },
}
```

The blocking wrapping (`erly-pg-blocking::PgClientError`) re-surfaces
these three variants verbatim and adds five blocking-only variants
(`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
`From<PgError> for PgClientError` lets blocking methods
`?`-propagate.

`BadRpc` fires when the reply carries a `{badrpc, Reason}`
envelope -- OTP's `rpc:call/4` wraps remote crashes and nodedown
in this shape (`rpc.erl::execute_call/3` lines 306-323). The
decoder moves the peer's reason term into the error verbatim,
preserving nested term storage.
`UnexpectedReply` fires when the reply is not a proper list and
is not a badrpc envelope (malformed wire shape).
`DecodeMember` fires when an element of the member list is not
a `Pid`. None of these is expected from a healthy peer.

The former `RpcEncode` variant is gone: `Rpc::new` is
infallible (`LocalCaller::creation` is `NonZeroU32`; ADR 0012),
so the encode path cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same
   input always produces same output. No interior mutability,
   no I/O, no `Adapter` state.
2. **`which_groups` reply passes through verbatim.** OTP's
   local-side updates delete the ETS row when membership
   drops to empty (`pg.erl` lines 478-479), so in
   single-node use every returned group has at least one
   member. In multi-node use the non-local update branch
   (`pg.erl` lines 518-526) does not perform the same empty
   check; a remote node removing its last member can leave a
   transient `{Group, [], LocalPids}` row in the ETS table
   until the next local update. `which_groups` returns
   whatever rows the ETS match yields; the decoder does not
   filter. Callers that need a hard non-empty guarantee
   cross-check `get_members(Scope, Group)` and treat an empty
   reply as "group not really present" themselves. *(The
   multi-node transient-empty behaviour is predicted from
   the OTP source; not exercised in single-node CI, which
   cannot create the cross-node timing condition.)*
3. **Unknown scope / empty table -> `Ok(vec![])` for
   `get_members` and `get_local_members`.** Both functions
   catch the ETS `badarg` server-side and reply `[]` even when
   the scope table does not exist (`pg.erl` lines 369-375 and
   391-398, each wrapping `ets:lookup_element` in
   `try ... catch error:badarg -> []`). The decoder treats an
   empty list as a valid empty reply, not an error.
4. **Unknown scope for `which_groups` -> `Err(BadRpc)`.**
   `pg:which_groups/1` (`pg.erl` lines 411-413) is the odd
   sibling: it calls `ets:match` with **no `try`/`catch`**
   around it, so an unknown scope lets the ETS `badarg`
   propagate, the rex worker exits, and OTP's `rpc:call/4`
   wraps the crash in `{badrpc, {'EXIT', {badarg, _}}}`
   (`rpc.erl::execute_call/3` lines 306-323). The decoder
   extracts the badrpc reason before the shape-level match and
   surfaces that envelope as `Err(PgError::BadRpc)`. This is the
   current, permanent OTP-23-through-29 behaviour -- the pg
   scope gen_server is not involved and does not crash. The
   asymmetry with item 3 lives in OTP, not in this codec;
   callers that want a uniform "unknown scope -> empty" view
   either pre-check the scope or treat `BadRpc` carrying an
   `{'EXIT', {badarg, _}}` reason as the same outcome at the
   call site.
5. **Group terms preserved verbatim.** `parse_which_groups_reply`
   returns `Vec<Term>` without any normalisation -- atoms stay
   atoms, tuples stay tuples, etc.
6. **Order is whatever OTP returns.** `pg.erl` documents both
   `which_groups` and `get_members` as returning processes /
   groups "in no specific order"; callers that need a stable
   ordering sort at the call site.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom`, `Pid` (from `erly-symbols`) -- the identity types this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Blocking drive loop.** `PgClient`, `connect`, `peer`, `close`, and
  the five blocking-only error variants (`Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`) live in `erly-pg-blocking`.
  ADR 0017 split that surface out so the sans-io property is
  preserved by construction.
- **Scope lifecycle (`start/1`, `start_link/0,1`).** These boot a
  `pg` scope gen_server on a node. On a standard OTP node the default
  scope is started by the kernel app; starting a scope on a peer via
  RPC is a node-provisioning operation, not a process-groups query or
  membership mutation. A provisioning-oriented crate is the right home
  if a caller profile surfaces; out of domain for this codec.
- **Subscriptions (`monitor_scope`, `monitor`, `demonitor`).**
  These return a `reference()` and start sending
  `{Ref, join|leave, Group, Pids}` messages to the calling
  process. `data_publisher:handle_call/3` stores and monitors that
  pid, removing the subscription on its `DOWN` message. A remote
  `rpc:call` runs the function in a short-lived rex worker; once
  the initial snapshot reply is sent, the worker exits and
  `data_publisher` removes its subscription. A later `demonitor`
  RPC runs in another worker and cannot flush the original
  mailbox. Adding ordinary encoders would expose a reference that
  never delivers events, which violates OTP semantics. Remote
  support requires a dedicated subscription crate with a
  long-lived peer process, event forwarding, stream ownership, and
  cleanup.
- **`which_local_groups/0,1`.** Marked `-doc false` /
  `@private` in `pg.erl` (lines 416-426). The functions appear
  in the module export table, but export makes an Erlang function
  callable rather than declaring it supported public API. OTP's
  explicit documentation markers define the boundary, so this
  internal helper is out of domain for a toolbox crate.
- **`data_publisher` callbacks.** `version/0`,
  `init_global_view/2`, `update_local_data/2`, etc. (lines
  151-164) are internal `data_publisher` machinery, not part
  of the public `pg` API.
- **`pg2` legacy module.** `pg2` was the OTP-22-and-earlier
  process-groups module, deprecated in OTP-23 and removed in
  OTP-27. Out of domain for our supported OTP-26+ range.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule. Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **`SortedMembers` typed shape.** `get_members` returns pids
  in arbitrary order; a typed wrapper that sorted on decode
  would help cluster diff workflows. *Engineering reason:*
  sort key is caller-specific (by node, by pid, by group
  membership); pre-sorting in the decoder would force every
  caller to re-sort. Speculative ergonomics; callers can sort
  the returned `Vec<Pid>` at the call site.

## Definition of done for v0.1

- All five encoders return correctly-shaped `RpcEnvelope`s per
  the OTP source citations above.
- All five decoders implemented (`which_groups`, the shared
  member-list decoder re-exported under both names, `join`, and
  `leave`).
- `LeaveOutcome` exposed for the `leave` `ok | not_joined` result.
- `default_scope()` exposed and verified to round-trip with the
  OTP literal atom `pg`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`), including the pid-list arg for join/leave.
- Decoder unit tests cover happy + malformed paths
  (`tests/decoding.rs`), including join (`ok`, non-ok, nolocal
  badrpc) and leave (`ok`->Left, `not_joined`->NotJoined, other).
- Differential oracle (ADR 0008 + ADR 0017): committed. The probe
  (`crates/xtask/oracles/pg/probe.erl`) starts a named `pg` scope on
  a live OTP peer, populates known groups with long-lived member pids,
  and captures raw `rpc:call` replies. 12 scenarios cover all five
  decoders across the populated / empty / absent-group / unknown-scope
  branches plus join (`ok`) and leave (`ok`/`not_joined`); the
  mutation scenarios spawn a fresh peer-local pid so `ensure_local`
  passes. Oracle at `crates/erly-pg/tests/fixtures/pg_oracle.toml`;
  regenerated by `cargo xtask gen-pg-oracle` against the mise-pinned
  OTP. Test at `tests/oracle.rs` runs by default.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` per ADR 0009.
- All five workspace gates green.
- Scope-doc Status set to `ready` (Release: v0.1); roadmap
  at-a-glance row reflects the post-split pair and ADR 0017
  reference.

## Trust model

Per-format crate tier. The decoders trust their input is the
bytes of a real OTP reply (delivered by an authenticated peer,
via a verified-cookie dist channel). Malformed bytes surface
as `PgError::UnexpectedReply` or `PgError::DecodeMember`, not
panics. No DoS hardening, no adversarial-input expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of
  work each; live callers serialise many calls per session
  but the BIF round-trip dominates total cost. `get_members`
  on a process-heavy group still returns a few KB of pids per
  KLOC; decoding cost stays linear in the wire size. The decoder
  retains one cheap `Pid` clone per member because `Term`'s custom
  stack-safe `Drop` prevents moving fields out of its variants in
  safe Rust.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of `pg` queries per
  second, or a single query against a group with tens of
  thousands of members.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`, 41 tests):
  construct reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `PgClient`.
- **Unit tests of encoders** (`tests/encoding.rs`, 24 tests): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly, including the pid-list third arg for join/leave.
  Sans-io.
- **Blocking-driven invariants** (in `erly-pg-blocking::
  tests::lifecycle` / `reply_unwrapping`): mock-adapter tests
  cover lifecycle invariants (reentrant in sequence, no extra
  envelopes on drop) and reply-shape envelopes for each BIF.
  These belong with the blocking client; the codec tests here are
  pure-function unit tests.
- **Real-OTP integration** (in `erly-pg-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. The boot eval starts the default scope and joins a
  long-lived pid into a known group; the test then queries it,
  and drives a full mutation round-trip -- `join` a peer-local
  pid into a fresh group, observe it via `get_members`, `leave`
  it (`Left`), and `leave` again (`NotJoined`). The `-blocking`
  crate inherits oracle discipline per ADR 0016 (adapter-crate
  carve-out).
- **Differential oracle** (`tests/oracle.rs`, 1 test): 12 scenarios
  against OTP-captured wire bytes. Covers `which_groups` populated / empty /
  unknown-scope (BadRpc), `get_members` multi-member / single-member /
  absent-group / unknown-scope (empty), `get_local_members` populated /
  absent, `join` (`ok`), and `leave` (`ok`->Left, `not_joined`->NotJoined).
  Runs by default; regenerate with
  `cargo xtask gen-pg-oracle`. Per ADR 0008 + ADR 0017.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`,
  3 tests): proptest generators for arbitrary group-term lists
  (`which_groups`) and arbitrary `Vec<Pid>` values
  (`get_members`, `get_local_members`); assert that
  `build_term(x) |> parse_*_reply` recovers `x` unchanged.
- **Inline error and term-description tests** (`src/error.rs`,
  10 tests): per-`PgError` variant display and
  `TermDescription`-family display tests.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync`
(pure functions). `!Send + Sync` constraints belong to the
live client. Sans-io per ADR 0002 -- this crate is
foundation-tier for the `pg` codec.

## Open questions

1. **Subscription surface.** See *Out of domain*. Live
   group-change notifications require a different I/O model
   (async message stream) than the BIF-call codec wraps.
2. **Cluster delegation.** `erly-cluster` does not currently
   expose `pg` verbs; the codec ships ready for that
   delegation when cluster's surface widens.

## Notes on design choices

- **Always-explicit scope on the wire.** OTP's default-scope
  shortcut (`which_groups/0` etc.) is a syntactic convenience
  on the BEAM side; on the wire we always send the explicit
  `(Scope, ...)` arg list. `default_scope()` exposes the atom
  `pg` so callers do not type the literal at every call
  site. Two codepaths in the encoder would multiply test
  surface without expressive gain.
- **`Group = Term`, not `Group = Atom`.** Per the OTP type
  definition `group() :: term()`. Closed-typing as `Atom`
  would reject the long tail (process groups keyed by
  tuples, integers, etc.); an open `Group` enum adds
  bookkeeping over plain `Term` with no caller that wants
  the discrimination yet.
- **Shared member-list decoder.** `get_members` and
  `get_local_members` have identical wire shapes (list of
  pids). One decoder, re-exported under both names.
