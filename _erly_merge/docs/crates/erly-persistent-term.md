# erly-persistent-term

Status: ready (ADR 0017 pair)
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`persistent_term` has been available since OTP 21.2, well within our
supported peer range; `get/2` since OTP 21.3)

## What this crate is

The sans-io codec for the read-only surface of the OTP `persistent_term`
module:

- `persistent_term:get/0` -- returns the entire persistent term dictionary
  as a list of `{Key, Value}` 2-tuples.
- `persistent_term:get/1` -- retrieves the value for a key; raises
  `error:badarg` when the key is absent (the codec maps the resulting
  `{badrpc, {'EXIT', {badarg, _}}}` wire shape to `Ok(None)`).
- `persistent_term:get/2` -- retrieves the value for a key or returns a
  caller-supplied default; never raises.
- `persistent_term:info/0` -- returns `#{count, memory}` statistics.

This crate owns the wire encoders, the reply decoders, the typed reply
shapes, and the codec error type. Pure functions over `erly_etf::Term`;
no I/O, no connection management, no `Adapter`.

The blocking client (`erly-persistent-term-blocking::PersistentTermClient`)
owns a `erly-erldist-blocking` adapter, calls these encoders, drives the RPC
round trip, and feeds the reply through these decoders. Tool builders that
want a synchronous client use that crate.

All four BIFs are implemented as NIFs in the BEAM runtime
(`erts/preloaded/src/persistent_term.erl`); they are called via `rpc:call/4`
like any other remote function call.

ADR 0017 is the sans-io / -live split this crate follows.

References:

- `~/github/erlang/otp/erts/preloaded/src/persistent_term.erl`:
  - `get/0` spec: lines 173-176 (returns `[{key(), value()}]`)
  - `get/1` spec: lines 192-196 (raises `badarg` when key absent)
  - `get/2` spec: lines 211-216 (returns Default when key absent)
  - `info/0` spec: lines 229-234 (returns `#{count, memory}` map)
  - `key() :: term()` type alias: line 144
  - `value() :: term()` type alias: line 146

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF.
pub fn encode_get_all_call() -> RpcEnvelope;
pub fn encode_get_call(key: Term) -> RpcEnvelope;
pub fn encode_get_default_call(key: Term, default: Term) -> RpcEnvelope;
pub fn encode_info_call() -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,          // proper list or Nil
    pub label: &'static str, // diagnostic; not on the wire
}

// Typed reply shapes.
pub struct PersistentTermInfo {
    pub count: u64,
    pub memory: u64,
}

// Decoders -- one per BIF.
pub fn parse_get_all_reply(
    term: Term, call: &'static str,
) -> Result<Vec<(Term, Term)>, PersistentTermError>;

pub fn parse_get_reply(
    term: Term, call: &'static str,
) -> Result<Option<Term>, PersistentTermError>;

pub fn parse_get_default_reply(
    term: Term, call: &'static str,
) -> Result<Term, PersistentTermError>;

pub fn parse_info_reply(
    term: Term, call: &'static str,
) -> Result<PersistentTermInfo, PersistentTermError>;
```

### `get/0` reply shape

OTP returns a proper list of `{Key, Value}` 2-tuples. Both Key and Value are
arbitrary `term()` (per `key() :: term()` and `value() :: term()` on lines
144 and 146). The decoder returns `Vec<(Term, Term)>` with both sides opaque.
An empty dictionary returns an empty Vec.

Any entry that is not a 2-tuple surfaces as `UnexpectedReply`. Non-list
reply shapes (including `{badrpc, _}`) surface as `UnexpectedReply`.

### `get/1` reply shape and the badarg EXIT mapping

`persistent_term:get/1` raises `error:badarg` when the key is absent
(`persistent_term.erl` lines 192-196). When called via `rpc:call/4`, OTP
wraps this as `{badrpc, {'EXIT', {badarg, Stacktrace}}}` on the wire.

The decoder recognises this exact nested structure and maps it to `Ok(None)`.
Any term that does not match this structure (including a bare atom, a list,
or a `{badrpc, nodedown}` shape) is returned as `Ok(Some(term))`. The
shape check is strict enough to avoid false positives from legitimate value
terms in practice: a value would have to be a 2-tuple whose first element is
the atom `badrpc` and whose second element is a 2-tuple `{'EXIT', {badarg,
_}}` to trigger a false positive.

### `get/2` reply shape

`persistent_term:get/2` never raises. OTP returns the stored value if the
key is present, or the Default argument if the key is absent. The decoder
returns the term unconditionally -- there is no wire-level distinction between
the two cases, and the caller chose the default at call time. The one
exception is a `{badrpc, Reason}` envelope (e.g. the remote node went down
mid-call): the decoder surfaces this as `Err(BadRpc)` rather than returning
the envelope as if it were the stored value or default.

### `info/0` reply shape

OTP returns a map `#{count := non_neg_integer(), memory := non_neg_integer()}`
with both keys guaranteed by the OTP source (`persistent_term.erl` lines
229-233). Unknown extra keys are silently tolerated (future OTP versions
could add new fields; rejecting them would be brittle). Missing required keys
surface as `MissingInfoKey`.

### Error type

```text
pub enum PersistentTermError {
    BadRpc          { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    MissingInfoKey  { call: &'static str, key: &'static str },
}
```

The blocking-client wrapping
(`erly-persistent-term-blocking::PersistentTermClientError`) re-surfaces all
three variants verbatim and adds five blocking-only variants (`Connect`,
`Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`). `From<PersistentTermError>`
lets the client methods `?`-propagate.

The former `RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012), so the encode path
cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same input always
   produces same output. No interior mutability, no I/O, no `Adapter`.
2. **`get/1` absent key -> `Ok(None)`.** The `{badrpc, {'EXIT', {badarg,
   _}}}` wire shape is decoded to `None`; it does not surface as an error.
3. **`get/2` is unconditional (absent badrpc).** The decoder returns the term
   without attempting to distinguish "value present" from "value == default".
   A `{badrpc, Reason}` envelope surfaces as `Err(BadRpc)` rather than being
   returned as a value.
4. **Unknown info keys tolerated.** `info/0` decoders skip unknown keys; only
   missing required keys surface as errors.
5. **Non-2-tuple entries in `get/0` are errors.** Malformed entries surface
   as `UnexpectedReply`.

## Out of scope

### Out of domain

- **Blocking drive loop.** `PersistentTermClient`, `connect`, `peer`, `close`,
  and the four blocking-only error variants live in
  `erly-persistent-term-blocking`. ADR 0017 (broadened by ADR 0029) split
  that surface out so the sans-io property is preserved by construction.
- **Mutating operations.** `put/2` and `erase/1` are mutating operations.
  This is a read-only query crate; mutations belong to a future
  `erly-persistent-term-control` earned by a consumer profile that does not
  yet exist.
- **`put_new/2`.** OTP-28.4+ only; mutating. Out of domain on both axes.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation rule. Sans-io
  foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **Differential oracle against OTP (ADR 0008 + ADR 0017).**
  ADR 0017 mandates that the sans-io codec crate owns the
  committed ADR-0008 differential oracle for its BIF family;
  ADR 0016 (adapter-crate carve-out) applies only to the
  `-blocking` sibling that threads already-decoded values
  through the dist stack, not to this codec crate that
  interprets OTP reply terms (matching `{badrpc, {'EXIT',
  {badarg, _}}}` for absent-key detection, decoding a
  `Term::Map` for `info/0`, walking `Vec<(Term, Term)>` for
  `get/0`). The oracle would be generated by `cargo xtask
  gen-persistent-term-oracle` and committed under
  `crates/erly-persistent-term/tests/fixtures/
  persistent_term_oracle.toml`.
  *Engineering reason:* a correct oracle probe for
  `get/1`'s absent-key path requires calling the mutating
  `persistent_term:put/2` BIF on the peer to establish a
  known key-value pair, then querying with a key that does
  not exist; this crosses the read-only / write-BIF boundary
  at fixture-setup time. Fixture construction that calls
  write BIFs on an ephemeral OTP node is a small but
  non-trivial xtask generator extension (the same constraint
  that defers the round-trip assertion for `get/1` present
  value in the realotp tests). The current hand-built unit
  tests in `tests/decoding.rs` plus the real-OTP integration
  test in `erly-persistent-term-blocking::tests::realotp`
  cover the gap in the interim.
  *Trigger:* when a consumer surfaces a wire-shape divergence
  that the hand-built unit tests could not catch, or when the
  xtask oracle-generator framework is extended to support
  write-BIF fixture setup.
- **Typed key parsing.** Keys in `get/0` are `term()` (per `key() :: term()`
  line 144); safe typed dispatch (e.g. routing on module-atom keys) requires
  the consumer to pattern-match the opaque `Term`. A typed key enum is not
  safe without knowing the consumer's key space. *Engineering reason:* the
  key space is open; a typed enum would either be incomplete or require a
  catch-all `Other(Term)` variant that defeats the purpose.
- **`get/1` present-value assertion in realotp tests.** Asserting a round-trip
  of a known key-value pair would require calling the mutating `put/2` BIF,
  which is out of domain for this crate. *Engineering reason:* the read-only
  scope prevents setting up the fixture. The absent-key case is tested via
  `get/1` -> `None` and the present-key case is covered by `get/2` -> value.

## Definition of done for v0.1

- All four encoders return correctly-shaped `RpcEnvelope`s per the OTP
  source citations above.
- All four decoders implemented: `get_all`, `get` (with badarg EXIT
  mapping), `get_default`, `info`.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover: `get/0` (empty, single, multiple, non-list,
  non-2-tuple entry); `get/1` (present atom, badarg EXIT absent, badrpc
  nodedown passes through as Some, badrpc EXIT undef passes through as
  Some); `get/2` (unconditional return); `info/0` (happy path, missing
  count, missing memory, unknown key tolerated, non-map reply, nil reply).
- Differential oracle (ADR 0008 + ADR 0017): deferred with
  engineering reason; see the *Deferred* section. The
  blocking-side `realotp` integration test covers the end-to-end
  path in the interim; the `-blocking` crate inherits per ADR 0016.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`; same-layer DAG
  over `erly-rpc` per ADR 0009.
- All five workspace gates green.
- Scope-doc Status set to `ready`; roadmap at-a-glance row reflects the
  post-split pair and ADR 0017 reference.

## Trust model

Per-format crate tier. The decoders trust their input is the bytes of a real
OTP reply (delivered by an authenticated peer, via a verified-cookie dist
channel). Malformed bytes surface as `PersistentTermError::UnexpectedReply`
or `MissingInfoKey`, not panics. No DoS hardening, no adversarial-input
expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of work each;
  live consumers serialise many calls per session but the BIF round-trip
  dominates total cost. `get/0` on a large persistent-term table returns a
  list; decoding cost stays linear in the wire size.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a workload
  that issues hundreds of `get/0` calls per second against a table with
  hundreds of entries, or a consumer that needs sub-microsecond decode
  latency.

## Test strategy

- **Unit tests of encoders** (`tests/encoding.rs`): call `encode_*_call` and
  assert the `(module, function, args)` shape directly. Sans-io.
- **Unit tests of decoders** (`tests/decoding.rs`): construct reply `Term`
  values directly and call `parse_*_reply` functions; assert typed results
  and per-error-variant shape. Sans-io; no `Adapter`, no
  `PersistentTermClient`.
- **Client-driven invariants** (in `erly-persistent-term-blocking::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover lifecycle
  invariants and reply-shape envelopes for each BIF.
- **Real-OTP integration** (in
  `erly-persistent-term-blocking::tests::realotp`): end-to-end against an
  `OtpFixture` ephemeral node. The `-blocking` crate inherits oracle
  discipline from this crate per ADR 0016 (adapter-crate carve-out).
- **Differential oracle (deferred).** See the *Deferred* section below.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`): 4 proptest
  cases covering `get_all`, `get` (present path), `get_default`, and `info`.
  The `info` case exercises `SmallInteger`/`Integer`/`BigInt` encoding of
  `count` and `memory` via a local `u64_to_term` helper -- particularly
  valuable for large `memory` values above i32::MAX that hit the BigInt
  little-endian accumulation path.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync` (pure
functions). Sans-io per ADR 0002 -- this crate is foundation-tier for the
`persistent_term` codec.

## Open questions

1. **Typed key dispatch.** When a consumer profile surfaces that routes on
   the structure of persistent-term keys (e.g. `{Module, SubKey}` tuples),
   a helper that pattern-matches `get/0` output by key shape would improve
   ergonomics. The primary design question is whether a partial typed-key
   enum (covering common shapes like `Atom` and `{Atom, Atom}`) is worth the
   incompleteness risk. Earns its place when a consumer profile surfaces.

## Notes on design choices

- **`get/1` absent -> `Ok(None)`, not `Err`.** The supervisor crate's
  `get_childspec` maps `{error, not_found}` -> `Ok(None)`. The `persistent_term`
  absent case is structurally different (a BIF exception wrapped by rpc:call)
  but the semantic intent is the same: "key absent" is an expected query
  result, not a codec-level error. Routing it to `Ok(None)` keeps the call
  site clean -- `match result { Ok(Some(v)) => ..., Ok(None) => ..., Err(e)
  => ... }` -- rather than requiring a special error variant for a
  first-class operational outcome.
- **`get/2` returns Term unconditionally (absent badrpc).** The BIF does not
  distinguish "key present" from "key absent" at the wire level; the caller
  chose the default and gets it back if the key is absent. Returning `Term`
  unconditionally is the correct abstraction. The decoder still checks for a
  `{badrpc, Reason}` envelope and surfaces it as `Err(BadRpc)` -- without
  that guard the RPC error envelope would be returned as if it were the stored
  value or the default.
- **`info/0` is a map, not a proplist.** OTP returns a native Erlang map
  (`#{ count => N, memory => N }`). The decoder operates on `Term::Map`
  pairs, unlike the proplist-based `count_children` in erly-supervisor.
  Unknown keys are tolerated on the same grounds: future OTP versions may
  add fields.
- **No ergonomic key helpers.** Unlike `sup_local` / `sup_pid` in
  erly-supervisor, `persistent_term` has no canonical key type -- the key
  is literally `term()`. Adding helpers would be speculative. The caller
  constructs the key `Term` directly.
