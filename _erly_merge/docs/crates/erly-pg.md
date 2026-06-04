# erly-pg

Status: ready (ADR 0017 pair)
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
the `pg` module itself is OTP-23+, so no older-version asymmetry
within our supported range)

## What this crate is

The sans-io codec for the query-only surface of the OTP `pg`
process-groups module:

- `pg:which_groups/0,1` -- list of groups known to the scope
  (may include transiently-empty groups in multi-node clusters;
  see Behavioural guarantees item 2).
- `pg:get_members/1,2` -- list of pids in a group (across the
  cluster, per the scope's overlay view).
- `pg:get_local_members/1,2` -- list of pids in a group running
  on the peer node specifically.

The arity-0 and arity-1 forms differ only in the default-scope
shortcut on the BEAM side (default scope atom is `pg`). This
crate always encodes the explicit `(Scope, ...)` form and
exposes a `default_scope()` helper for the atom `pg`; the
no-scope shortcut adds no expressive power on the wire.

This crate owns the wire encoders, the reply decoders, the
typed reply shapes, and the codec error type. Pure functions
over `erly_etf::Term`; no I/O, no connection management, no
`Adapter`.

Two consumer profiles compose against this surface:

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
phase-9.5 BIF-query wrapper ships as a codec at layer 4 + a
blocking client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/pg.erl`:
  - `which_groups/0,1` spec lines 403-413
  - `get_members/1,2` spec lines 357-375
  - `get_local_members/1,2` spec lines 380-398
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

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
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

// The default-scope atom. `Atom::from_utf8("pg")` is the
// statically-known scope name; this helper centralises it.
pub fn default_scope() -> Atom;
```

### Group representation

`group() :: term()` per the OTP type definition. Groups are
arbitrary Erlang terms -- usually atoms in practice, but any
term is legal (tuples, integers, binaries). Encoders take
`Term` directly so the consumer is not lossy about non-atom
groups; decoders return `Vec<Term>` from `which_groups`.

Consumers that statically know their groups are atoms can call
`Term::Atom(...)` at the call site without an intermediate
type. Closed-typing groups as `Atom` here would force atoms-
only consumers and reject the long tail; an open `Group` enum
adds no value over `Term`.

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
in this shape (`rpc.erl::execute_call/3` lines 306-323).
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
   filter. Consumers that need a hard non-empty guarantee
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
   calls `is_badrpc` before the shape-level match and surfaces
   that envelope as `Err(PgError::BadRpc)`. This is the
   current, permanent OTP-23-through-29 behaviour -- the pg
   scope gen_server is not involved and does not crash. The
   asymmetry with item 3 lives in OTP, not in this codec;
   consumers that want a uniform "unknown scope -> empty" view
   either pre-check the scope or treat `BadRpc` carrying an
   `{'EXIT', {badarg, _}}` reason as the same outcome at the
   call site.
5. **Group terms preserved verbatim.** `parse_which_groups_reply`
   returns `Vec<Term>` without any normalisation -- atoms stay
   atoms, tuples stay tuples, etc.
6. **Order is whatever OTP returns.** `pg.erl` documents both
   `which_groups` and `get_members` as returning processes /
   groups "in no specific order"; consumers that need a stable
   ordering sort at the call site.

## Out of scope

### Out of domain

- **Blocking drive loop.** `PgClient`, `connect`, `peer`, `close`, and
  the four blocking-only error variants live in `erly-pg-blocking`.
  ADR 0017 split that surface out so the sans-io property is
  preserved by construction.
- **Mutating `pg` operations.** `join/2,3`, `leave/2,3`,
  `start/1`, `start_link/0,1` are mutating operations that
  change cluster-wide group membership. This is a *runtime-
  only-query* crate; mutating membership belongs to a
  `erly-pg-control` sibling earned by a consumer profile
  (deploy automation, controlled fan-out) that does not yet
  exist.
- **Subscriptions (`monitor_scope`, `monitor`, `demonitor`).**
  These return a `reference()` and start sending
  `{Ref, join|leave, Group, Pids}` messages to the calling
  process. The wire shape is point-query plus an asynchronous
  message stream; supporting it requires a different I/O model
  than the BIF-call envelopes the rest of phase 9.5 follows.
  Belongs in a future `erly-pg-monitor` (or a unified
  `erly-monitors` if other monitor flavours surface), earned
  by a consumer profile that wants live group-change
  notifications without polling.
- **`which_local_groups/0,1`.** Marked `-doc false` /
  `@private` in `pg.erl` (lines 416-426). OTP treats this as
  an internal API; out of domain for a toolbox crate.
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
  sort key is consumer-specific (by node, by pid, by group
  membership); pre-sorting in the decoder would force every
  consumer to re-sort. Lands when a consumer's preferred sort
  order is the obvious default.
- **Differential oracle against OTP (ADR 0008 + ADR 0017).**
  ADR 0017 mandates that the sans-io codec crate owns the
  committed ADR-0008 differential oracle for its BIF family;
  ADR 0016 (adapter-crate carve-out) applies only to the
  `-blocking` sibling that threads already-decoded values
  through the dist stack, not to this codec crate that
  interprets OTP reply terms (arbitrary group-id term lists
  for `which_groups`; pid-list decode for `get_members` /
  `get_local_members`). The oracle would be generated by
  `cargo xtask gen-pg-oracle` and committed under
  `crates/erly-pg/tests/fixtures/pg_oracle.toml`.
  *Engineering reason:* generating the oracle requires a live
  OTP node with `pg` scope started and at least one process
  registered in a known group; the xtask probe needs to drive
  `pg:join/3` (a write BIF) to create a fixture group before
  calling the read BIFs. The current hand-built unit tests do
  not yet cover the OTP-byte-level encoding for group-id terms
  beyond the atom case.
  *Trigger:* when a consumer surfaces a wire-shape divergence
  that the hand-built unit tests could not catch, or when the
  xtask oracle-generator framework is extended to support
  write-BIF fixture setup for `pg` groups.

## Definition of done for v0.1

- All three encoders return correctly-shaped `RpcEnvelope`s per
  the OTP source citations above.
- All three decoders implemented (two distinct shapes -- the
  member-list decoder is re-exported under both names since
  the wire shape is identical).
- `default_scope()` exposed and verified to round-trip with the
  OTP literal atom `pg`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover happy + malformed paths
  (`tests/decoding.rs`).
- Differential oracle (ADR 0008 + ADR 0017): deferred with
  engineering reason; see the *Deferred* section. The
  blocking-side `realotp` integration test covers the end-to-end
  path in the interim; the `-blocking` crate inherits per ADR 0016.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` and `erly-erldist` per
  ADR 0009.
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
  work each; live consumers serialise many calls per session
  but the BIF round-trip dominates total cost. `get_members`
  on a process-heavy group still returns a few KB of pids per
  KLOC; decoding cost stays linear in the wire size.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of `pg` queries per
  second, or a single query against a group with tens of
  thousands of members.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `PgClient`.
- **Unit tests of encoders** (`tests/encoding.rs`): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly. Sans-io.
- **Blocking-driven invariants** (in `erly-pg-blocking::
  tests::lifecycle` / `reply_unwrapping`): mock-adapter tests
  cover lifecycle invariants (reentrant in sequence, no extra
  envelopes on drop) and reply-shape envelopes for each BIF.
  These belong with the blocking client; the codec tests here are
  pure-function unit tests.
- **Real-OTP integration** (in `erly-pg-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. Default scope is started by the kernel app
  (`start_pg` setting); the realotp test joins a transient
  pid into a known group, queries it, and leaves. The
  `-blocking` crate inherits oracle discipline per ADR 0016
  (adapter-crate carve-out).
- **Differential oracle (deferred).** See the *Deferred* section.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`):
  proptest generators for arbitrary group-term lists
  (`which_groups`) and arbitrary `Vec<Pid>` values
  (`get_members`, `get_local_members`); assert that
  `build_term(x) |> parse_*_reply` recovers `x` unchanged.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync`
(pure functions). `!Send + Sync` constraints belong to the
live client. Sans-io per ADR 0002 -- this crate is
foundation-tier for the `pg` codec.

## Open questions

1. **Subscription surface.** See *Out of domain*. A
   `erly-pg-monitor` (or unified `erly-monitors`) earns its
   place when a consumer wants live group-change
   notifications. Open until a consumer profile surfaces.
2. **Cluster delegation.** `erly-cluster` does not currently
   expose `pg` verbs; the codec ships ready for that
   delegation when cluster's surface widens. Trigger is a
   `Session::process_groups()` / `Session::group_members()`
   consumer profile.

## Notes on design choices

- **Always-explicit scope on the wire.** OTP's default-scope
  shortcut (`which_groups/0` etc.) is a syntactic convenience
  on the BEAM side; on the wire we always send the explicit
  `(Scope, ...)` arg list. `default_scope()` exposes the atom
  `pg` so consumers do not type the literal at every call
  site. Two codepaths in the encoder would multiply test
  surface without expressive gain.
- **`Group = Term`, not `Group = Atom`.** Per the OTP type
  definition `group() :: term()`. Closed-typing as `Atom`
  would reject the long tail (process groups keyed by
  tuples, integers, etc.); an open `Group` enum adds
  bookkeeping over plain `Term` with no consumer that wants
  the discrimination yet.
- **Shared member-list decoder.** `get_members` and
  `get_local_members` have identical wire shapes (list of
  pids). One decoder, re-exported under both names.
