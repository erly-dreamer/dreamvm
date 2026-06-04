# erly-global

Status: ready (ADR 0017 pair)
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
the `global` module has been part of kernel since the earliest
supported BEAM, so no version asymmetry within our range)

## What this crate is

The sans-io codec for the query-only surface of the OTP `global`
name-registration module:

- `global:registered_names/0` -- list of all globally-registered
  names in the cluster.
- `global:whereis_name/1` -- the pid currently registered under a
  given name, or `undefined`.

This crate owns the wire encoders, the reply decoders, the typed
reply shapes, and the codec error type. Pure functions over
`erly_etf::Term`; no I/O, no connection management, no
`Adapter`.

Two consumer profiles compose against this surface:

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
phase-9.5 BIF-query wrapper ships as a codec at layer 4 + a
live client at layer 5.

References:

- `~/github/erlang/otp/lib/kernel/src/global.erl`:
  - `whereis_name/1` spec lines 380-383 (`-doc` block at 376-379)
  - `registered_names/0` spec lines 530-535
  - Public export list lines 131-140
  - `info/0` marked `-doc false` line 711
- `~/github/erlang/otp/lib/kernel/doc/references/global.md` --
  canonical module documentation.

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF.
pub fn encode_registered_names_call() -> RpcEnvelope;
pub fn encode_whereis_name_call(name: Term) -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

// Decoders -- one per reply shape.
pub fn parse_registered_names_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Term>, GlobalError>;

pub fn parse_whereis_name_reply(
    term: Term, call: &'static str,
) -> Result<Option<Pid>, GlobalError>;
```

### Name representation

`Name :: term()` per the OTP type definition. Names are
arbitrary Erlang terms -- usually atoms or tuples in practice,
but any term is legal. Encoders take `Term` directly; the
`registered_names` decoder returns `Vec<Term>`.

Closed-typing names as `Atom` here would reject the long tail
(global-registered names keyed by tuples, e.g. `{shard, 17}`);
an open `Name` enum adds bookkeeping over plain `Term` with no
consumer that wants the discrimination yet.

### Error type

```text
pub enum GlobalError {
    BadRpc { call: &'static str, reason: Box<Term> },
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
preserves the full reason term so consumers can distinguish
`nodedown` from `{'EXIT', system_limit}` and other crash shapes.

`UnexpectedReply` fires when the reply is neither a list (for
`registered_names`) nor a `pid()` / `undefined` (for
`whereis_name`). The full term is preserved in the error so
consumers can diagnose without re-issuing the call.

The former `RpcEncode` variant is gone: `Rpc::new` is
infallible (`LocalCaller::creation` is `NonZeroU32`; ADR 0012),
so the encode path cannot fail.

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
   ETS table-scan order is unspecified. Consumers that need a
   stable ordering sort at the call site.

## Out of scope

### Out of domain

- **Blocking drive loop.** `GlobalClient`, `connect`, `peer`, `close`,
  and the four blocking-only error variants live in
  `erly-global-blocking`. ADR 0017 split that surface out so the
  sans-io property is preserved by construction.
- **Mutating `global` operations.** `register_name/2,3`,
  `unregister_name/1`, `re_register_name/2,3`,
  `register_name_external/2,3`, `unregister_name_external/1`
  are mutating operations that change cluster-wide name
  ownership. This is a *runtime-only-query* crate; mutating
  registrations belongs to a `erly-global-control` sibling
  earned by a consumer profile that does not yet exist.
- **Distributed locking primitives.** `set_lock/1,2,3`,
  `del_lock/1,2`, `trans/2,3,4` are cluster-coordination
  primitives, not point queries. Belong to a future
  `erly-global-locks` (or unified `erly-cluster-locks`) if a
  consumer profile surfaces.
- **`send/2`.** Sends a message to a globally-registered pid;
  has side effects on the remote process. Belongs to a
  `erly-global-send` (or generic message-injection) crate if a
  consumer profile surfaces. Equivalent shape can be built by
  combining `whereis_name` + low-level `dist` message
  injection.
- **Cluster sync / disconnect.** `sync/0,1`, `disconnect/0`,
  `start/0`, `start_link/0`, `stop/0` are lifecycle / cluster-
  coordination operations, not queries.
- **Conflict-resolution callbacks.** `random_exit_name/3`,
  `random_notify_name/3`, `notify_all_name/3` are functions
  registered as conflict-resolution callbacks during
  `register_name/3`; they are not point queries themselves.
- **`info/0`.** Marked `-doc false` in `global.erl` line 711.
  Internal API; out of domain for a toolbox crate.
- **`global_group` and `global_search`.** Sibling modules
  outside `global`'s own surface. Out of domain here; earn
  their own crate when a consumer profile surfaces.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule. Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **Batch `whereis_name` over a list of names.** A
  `whereis_many([Name1, Name2, ...])` shape would amortise RPC
  round-trip cost for tools that look up dozens of names at a
  time. *Engineering reason:* OTP exposes no batched
  `whereis_name` BIF; emulating one would compose at the
  blocking-client tier (multiple `whereis_name` calls overlapped
  through a single adapter), not the codec tier. Lands at
  `erly-global-blocking` if a consumer needs it; not earned at
  v0.1.
- **Differential oracle against OTP (ADR 0008 + ADR 0017).**
  ADR 0017 mandates that the sans-io codec crate owns the
  committed ADR-0008 differential oracle for its BIF family;
  ADR 0016 (adapter-crate carve-out) applies only to the
  `-blocking` sibling that threads already-decoded values
  through the dist stack, not to this codec crate that
  interprets OTP reply terms (arbitrary name-term list for
  `registered_names`; `pid() | undefined` discriminant for
  `whereis_name`). The oracle would be generated by
  `cargo xtask gen-global-oracle` and committed under
  `crates/erly-global/tests/fixtures/global_oracle.toml`.
  *Engineering reason:* generating the oracle requires a live
  OTP node with at least one name registered via
  `global:register_name/2` (a write BIF) so the read BIFs
  return non-empty replies; the `undefined` sentinel path for
  `whereis_name` also needs a named fixture to confirm the
  exact wire encoding of the atom. The current hand-built unit
  tests do not yet capture the OTP-byte-level encoding of the
  name-list and `undefined` sentinel shapes.
  *Trigger:* when a consumer surfaces a wire-shape divergence
  that the hand-built unit tests could not catch, or when the
  xtask oracle-generator framework is extended to support
  write-BIF fixture setup for global names.

## Definition of done for v0.1

- Both encoders return correctly-shaped `RpcEnvelope`s per the
  OTP source citations above.
- Both decoders implemented.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover happy + malformed paths
  (`tests/decoding.rs`), including the `undefined`-atom
  `whereis_name` path.
- Differential oracle (ADR 0008 + ADR 0017): deferred with
  engineering reason; see the *Deferred* section. The
  blocking-side `realotp` integration test covers the end-to-end
  path in the interim; the `-blocking` crate inherits per ADR 0016.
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
  work each; live consumers serialise many calls per session
  but the BIF round-trip dominates total cost.
  `registered_names` on a busy cluster returns a list of all
  globally-registered names; decoding cost stays linear in
  the wire size.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of `global` queries per
  second or a single `registered_names` against a cluster
  with tens of thousands of global names.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `GlobalClient`.
- **Unit tests of encoders** (`tests/encoding.rs`): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly. Sans-io.
- **Blocking-driven invariants** (in `erly-global-blocking::
  tests::lifecycle` / `reply_unwrapping`): mock-adapter tests
  cover lifecycle invariants and reply-shape envelopes for
  each BIF.
- **Real-OTP integration** (in `erly-global-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. The realotp test registers a known name globally,
  queries `whereis_name` and `registered_names`, and asserts
  the expected shape. The `-blocking` crate inherits oracle
  discipline per ADR 0016 (adapter-crate carve-out).
- **Differential oracle (deferred).** See the *Deferred* section.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`):
  proptest generators for arbitrary name-term lists
  (`registered_names`) and arbitrary `Pid`/`undefined` values
  (`whereis_name`); assert that `build_term(x) |> parse_*_reply`
  recovers `x` unchanged. Covers the full legal input space, not
  just the hand-curated unit-test cases.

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
   of which are out of scope here. Open until a consumer
   profile surfaces with a specific need.
2. **Cluster delegation.** `erly-cluster` does not currently
   expose `global` verbs; the codec ships ready for that
   delegation when cluster's surface widens. Trigger is a
   `Session::registered_globally()` / `Session::whereis_global()`
   consumer profile.

## Notes on design choices

- **`Name = Term`, not `Name = Atom`.** Per the OTP type
  definition `Name :: term()`. Closed-typing as `Atom` would
  reject the long tail (names keyed by tuples or integers);
  an open `Name` enum adds bookkeeping over plain `Term`
  with no consumer that wants the discrimination yet.
- **No `erly-erldist` dep.** The sans-io codec needs only
  `erly-symbols`, `erly-etf`, and `erly-rpc`. Same-layer
  DAG over `erly-rpc` per ADR 0009. The live sibling pulls
  in the dist stack.
- **Two BIFs, two decoders -- not collapsed.** Unlike `erly-pg`'s
  `get_members` / `get_local_members` sharing a wire shape,
  `registered_names` (list of terms) and `whereis_name`
  (`pid() | undefined`) are distinct shapes. Two
  pure-function decoders, no aliasing.
