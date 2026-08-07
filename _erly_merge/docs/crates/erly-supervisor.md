# erly-supervisor

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default).
`which_child/2` requires OTP 28+; older peers surface `BadRpc`.
`stop/1,3` requires OTP 29+; older peers surface `BadRpc`.

## What this crate is

The sans-io codec for the live RPC surface of the OTP `supervisor`
module covered at v0.1:

- `supervisor:which_children/1` -- list of all child specs and their
  current process state for a given supervisor.
- `supervisor:which_child/2` -- retrieve one child's current state by
  identifier on OTP 28+.
- `supervisor:count_children/1` -- four-counter summary (`specs`,
  `active`, `supervisors`, `workers`) of a supervisor's child
  population.
- `supervisor:get_childspec/2` -- retrieve a single child spec by id.
- `supervisor:get_callback_module/1` -- resolve the callback module
  for a supervisor pid.
- `supervisor:check_childspecs/1,2` -- validate child specifications,
  optionally for an `auto_shutdown` mode.
- `supervisor:start_child/2` -- start a dynamic or regular child.
- `supervisor:restart_child/2`, `terminate_child/2`, and
  `delete_child/2` -- mutate existing child specs.
- `supervisor:stop/1,3` -- synchronously stop a supervisor and its
  process tree, optionally with an explicit reason and timeout.

This crate owns the wire encoders, the reply decoders, the typed reply
shapes, and the codec error type. Pure functions over `erly_etf::Term`;
no I/O, no connection management, no `Adapter`.

Two caller profiles compose against this surface:

- **Blocking**: `erly-supervisor-blocking::SupervisorClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives the
  RPC round trip, and feeds the reply through these decoders. Tool
  builders that want a synchronous client use that crate.
- **Sans-io**: `erly-cluster` may delegate to these encoders when
  its session earns supervisor verbs. Not wired at v0.1 -- the codec
  ships ready for that delegation when cluster's surface widens.

ADR 0017 is the sans-io / -blocking split this crate follows: each
live-node BIF-query wrapper ships as a codec at layer 4 + a blocking
client at layer 5.

References:

- `~/github/erlang/otp/lib/stdlib/src/supervisor.erl`:
  - `which_children/1` spec lines 777-784; handler lines 1162-1191
  - `count_children/1` spec lines 822-830; handler lines 1213-1235
  - `get_childspec/2` spec lines 752-758; handler lines 1154-1161
  - `which_child/2` spec lines 795-804 (OTP-28+)
  - `child_spec()` type definition lines 410-421
  - `sup_ref()` type definition lines 401-409
  - `child_id()` type alias line 343
  - `workers()` type notation lines 355-356

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF, plus typed start_child and sup_ref helpers.
pub fn encode_which_children_call(sup_ref: Term) -> RpcEnvelope;
pub fn encode_which_child_call(sup_ref: Term, id: Term) -> RpcEnvelope;
pub fn encode_check_childspecs_call(child_specs: Term) -> RpcEnvelope;
pub fn encode_check_childspecs_with_auto_shutdown_call(
    child_specs: Term, auto_shutdown: AutoShutdown,
) -> RpcEnvelope;
pub fn encode_count_children_call(sup_ref: Term) -> RpcEnvelope;
pub fn encode_get_childspec_call(sup_ref: Term, id: Term) -> RpcEnvelope;
pub fn encode_get_callback_module_call(pid: Pid) -> RpcEnvelope;
pub fn encode_start_child_call(sup_ref: Term, child_spec_or_args: Term) -> RpcEnvelope;
pub fn encode_start_child_call_typed(sup_ref: Term, spec: &ChildSpec) -> RpcEnvelope;
pub fn encode_restart_child_call(sup_ref: Term, id: Term) -> RpcEnvelope;
pub fn encode_terminate_child_call(sup_ref: Term, id: Term) -> RpcEnvelope;
pub fn encode_delete_child_call(sup_ref: Term, id: Term) -> RpcEnvelope;
pub fn encode_stop_call(sup_ref: Term) -> RpcEnvelope;
pub fn encode_stop_with_reason_call(
    sup_ref: Term,
    reason: Term,
    timeout: SupervisorTimeout,
) -> RpcEnvelope;

pub fn sup_local(name: Atom) -> Term;   // bare atom form
pub fn sup_pid(pid: Pid) -> Term;       // pid form

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed child spec builder (map-form only; canonical since OTP-18).
pub struct ChildSpec {
    pub id: Term,                  // child_id() :: term()
    pub start: ChildStart,         // mfargs() encoded as {M, F, Args}
    pub restart: Option<Restart>,
    pub shutdown: Option<Shutdown>,
    pub child_type: Option<ChildSpecType>,
    pub modules: Option<Modules>,
}
pub struct ChildStart {
    pub module: Atom,
    pub function: Atom,
    pub args: Vec<Term>,
}
impl ChildStart {
    pub fn new(module: Atom, function: Atom, args: Vec<Term>) -> Self;
}
impl ChildSpec {
    pub fn new(id: Term, start: ChildStart) -> Self;
    pub fn with_restart(self, restart: Restart) -> Self;
    pub fn with_shutdown(self, shutdown: Shutdown) -> Self;
    pub fn with_child_type(self, child_type: ChildSpecType) -> Self;
    pub fn with_modules(self, modules: Modules) -> Self;
    pub fn encode(&self) -> Term;  // #{id => Id, start => {M,F,Args}, ...}
}

pub enum Restart      { Permanent, Transient, Temporary }
pub enum Shutdown     { Brutal, Millis(u64), Infinity }
pub enum ChildSpecType { Worker, Supervisor }
pub enum Modules      { List(Vec<Atom>), Dynamic }

// Typed reply shapes.
pub struct ChildInfo {
    pub id: Term,               // `undefined` atom passes through verbatim (simple_one_for_one sentinel)
    pub child: ChildState,
    pub child_type: ChildType,
    pub modules: ChildModules,
}

pub enum ChildState { Pid(Pid), Restarting, Undefined }
pub enum ChildType  { Worker, Supervisor }
pub enum ChildModules { Static(Vec<Atom>), Dynamic }

pub struct ChildCounts {
    pub specs: u64,
    pub active: u64,
    pub supervisors: u64,
    pub workers: u64,
}

pub struct RestartChildOk {
    pub child: Option<Pid>,
    pub info: Option<Term>,
}

pub enum StartChildResult {
    Started { child: Option<Pid> },
    StartedWithInfo { child: Option<Pid>, info: Term },
    AlreadyPresent,
    AlreadyStarted { child: Option<Pid> },
    StartError { reason: Term },
}

pub enum ChildMutationReason {
    Running,
    Restarting,
    NotFound,
    SimpleOneForOne,
    Other(Box<Term>),
}

pub enum SupervisorTimeout {
    Millis(u64),
    Infinity,
}

// Decoders -- one per BIF.
pub fn parse_which_children_reply(
    term: Term, call: &'static str,
) -> Result<Vec<ChildInfo>, SupervisorError>;

pub fn parse_which_child_reply(
    term: Term, call: &'static str,
) -> Result<Option<ChildInfo>, SupervisorError>;

pub fn parse_check_childspecs_reply(
    term: Term, call: &'static str,
) -> Result<ChildSpecValidation, SupervisorError>;

pub fn parse_count_children_reply(
    term: Term, call: &'static str,
) -> Result<ChildCounts, SupervisorError>;

pub fn parse_get_childspec_reply(
    term: Term, call: &'static str,
) -> Result<Option<Term>, SupervisorError>;

pub fn parse_get_callback_module_reply(
    term: Term, call: &'static str,
) -> Result<Atom, SupervisorError>;

pub fn parse_start_child_reply(
    term: Term, call: &'static str,
) -> Result<StartChildResult, SupervisorError>;

pub fn parse_restart_child_reply(
    term: Term, call: &'static str,
) -> Result<RestartChildOk, SupervisorError>;

pub fn parse_terminate_child_reply(
    term: Term, call: &'static str,
) -> Result<(), SupervisorError>;

pub fn parse_delete_child_reply(
    term: Term, call: &'static str,
) -> Result<(), SupervisorError>;

pub fn parse_stop_reply(
    term: Term, call: &'static str,
) -> Result<(), SupervisorError>;
```

### Stopping supervisors

`stop/1` and `stop/3` are available on OTP 29 and later. Both calls
return only after the supervisor has terminated its process tree.
`stop/1` uses reason `normal` and timeout `infinity`.

`stop_with_reason` preserves the reason as an arbitrary `Term` and
accepts a typed `SupervisorTimeout`. Finite values are non-negative
milliseconds and encode canonically across ETF integer widths.
`Infinity` encodes as the atom `infinity`. If the supervisor does not
stop before a finite timeout, or does not exist, `rpc:call` returns a
`{badrpc, Reason}` envelope and the decoder returns
`SupervisorError::BadRpc`.

Do not call either operation from a child of the target supervisor.
OTP documents that this deadlocks until the child shutdown timeout or
the explicit stop timeout expires.

### SupRef and child_id representation

`sup_ref() :: atom() | {Name, Node} | {global, Name} | {via, Mod, Name} | pid()`
per the OTP type definition (supervisor.erl line 401-409). Encoders take
`Term` directly so all five wire forms compose without conversion noise.
`sup_local(name: Atom)` and `sup_pid(pid: Pid)` are ergonomic helpers for
the two most common forms. No `SupRef` enum -- the open-Term approach
matches the `Group = Term` choice in `erly-pg` and avoids boxing all
five variants for no benefit at v0.1.

`child_id() :: term()` per supervisor.erl line 343. Encoders take `Term`
directly. No helper -- the id is always caller-supplied.

### Child query reply shapes

OTP returns a list of `{Id, Child, Type, Modules}` 4-tuples.
On OTP 28+, `which_child/2` wraps one identical tuple in `{ok, Tuple}`
or returns `{error, not_found}`. Its decoder returns
`Option<ChildInfo>`.

- **Id**: preserved verbatim as the raw `Term`. The `undefined`
  atom appears for `simple_one_for_one` supervisors (where all
  children share one spec) and is kept as `Term::Atom("undefined")`
  rather than being mapped to `None`; callers that need to
  distinguish the two senses of `undefined` (terminated child vs.
  `simple_one_for_one` spec sharing) query the supervisor's
  `restart_strategy` separately.
- **Child**: decoded as `ChildState`. Three valid wire atoms / types:
  `pid()` -> `Pid(p)`, `restarting` atom -> `Restarting`, `undefined`
  atom -> `Undefined` (terminated temporary children).
- **Type**: decoded as `ChildType`. Two valid wire atoms: `worker` ->
  `Worker`, `supervisor` -> `Supervisor`.
- **Modules**: decoded as `ChildModules`. `dynamic` atom -> `Dynamic`;
  `[module()]` list of atoms -> `Static(vec)`.

Any unrecognised discriminant in Child, Type, or Modules fields surfaces
as `DecodeChild` with the full parent tuple described.

### `count_children` reply shape

OTP returns a proplist `[{specs,N}, {active,N}, {supervisors,N},
{workers,N}]` (supervisor.erl lines 1213-1235). All four keys are
guaranteed by the OTP source. Unknown extra keys are silently tolerated
-- future OTP versions could add new counters and rejecting them would
be brittle. Missing required keys surface as `MissingCountKey`.

### `get_childspec` reply shape

OTP returns `{ok, ChildSpec}` when found or `{error, not_found}` when
the id does not exist (supervisor.erl lines 752-758, 1154-1161).

The decoder maps:
- `{ok, Spec}` -> `Ok(Some(Term))` -- spec is returned opaque at v0.1.
- `{error, not_found}` -> `Ok(None)`.
- Any other shape -> `Err(UnexpectedReply)`.

`child_to_spec/1` has always returned `ChildSpec` as a map since
`get_childspec/2` was introduced in OTP-18.0.
The `child_spec()` type definition accepts both map and tuple forms as
*input* (e.g. for `start_child/2`), but `get_childspec/2` exclusively
returns the map form. Both pass through unchanged since the Term is
opaque at v0.1.

### Destructive verbs

`restart_child/2`, `terminate_child/2`, and `delete_child/2` are
mutating verbs. They land in this crate alongside the read-only
queries per the canonical workspace decision; future tier-based
crate feature flags can carve out a read-only-by-construction
subset if a caller surfaces who needs that property.

**`restart_child(SupRef, Id)` returns
`Result<RestartChildOk, SupervisorError>`.** OTP returns
`{ok, Pid}` or `{ok, Pid, Info}`; the typed result collapses both
into `RestartChildOk { pid, info: Option<Term> }` where `info` is
`Some` only for the 3-tuple form. Documented `{error, Reason}`
outcomes (`running`, `restarting`, `not_found`, `simple_one_for_one`,
plus term-shaped start-link failures like `{already_started, Pid}`)
surface via `SupervisorError::ChildMutationFailed { reason:
ChildMutationReason }`. The `simple_one_for_one` arm fires for every
`restart_child` call against a `simple_one_for_one` supervisor
(`supervisor.erl:1113-1114`).

**`terminate_child(SupRef, Id)` returns
`Result<(), SupervisorError>`.** OTP returns `ok` on success;
typed reasons `not_found` and `simple_one_for_one` surface via
`ChildMutationFailed`.

**`delete_child(SupRef, Id)` returns
`Result<(), SupervisorError>`.** OTP returns `ok` on success;
typed reasons `running`, `restarting`, `not_found`, and
`simple_one_for_one` surface via `ChildMutationFailed`.

**`start_child(SupRef, ChildSpecOrArgs)` returns
`Result<StartChildResult, SupervisorError>`.** OTP's
`startchild_ret()` covers five wire shapes:

```text
{ok, Child :: pid() | 'undefined'}      -- Started { child: Option<Pid> }
{ok, Child, Info :: term()}             -- StartedWithInfo { child, info }
{error, already_present}                -- AlreadyPresent
{error, {already_started, Child}}       -- AlreadyStarted { child: Option<Pid> }
{error, Reason :: term()}               -- StartError { reason: Term }
```

`child` is `Option<Pid>` because `undefined` (ignore case) is a valid
return in both the 2-tuple and 3-tuple forms (`supervisor.erl:1049-1053`).
`child_spec_or_args` is an open `Term`: for regular supervisors this is a
child spec (map form since OTP-18, or legacy 6-tuple for backward compat);
for `simple_one_for_one` supervisors it is a list of extra args. The typed
`ChildSpec` builder ships as `encode_start_child_call_typed(sup_ref, &ChildSpec)`
(map-form only). Its `ChildStart` carries the concrete argument terms OTP
passes to the start function; it does not use identity-only
`erly_symbols::Mfa`, whose arity cannot preserve those terms. The raw-Term
path remains for the legacy 6-tuple and `simple_one_for_one` extra-arg lists.

`ChildMutationReason::Other(Box<Term>)` is the forward-compatible
catch-all (and is what `restart_child`'s arbitrary start-link
failure terms route through). Unknown atoms in the failure
position also route there rather than fabricating a typed reason
-- consistent with the no-fabrication discipline.

Encoders: `encode_restart_child_call(sup_ref, id) -> RpcEnvelope`,
`encode_terminate_child_call(sup_ref, id) -> RpcEnvelope`,
`encode_delete_child_call(sup_ref, id) -> RpcEnvelope`,
`encode_start_child_call(sup_ref, child_spec_or_args) -> RpcEnvelope`.

Decoders: `parse_restart_child_reply(term, call) ->
Result<RestartChildOk, SupervisorError>`,
`parse_terminate_child_reply(term, call) ->
Result<(), SupervisorError>`,
`parse_delete_child_reply(term, call) ->
Result<(), SupervisorError>`,
`parse_start_child_reply(term, call) ->
Result<StartChildResult, SupervisorError>`.

### Error type

```text
pub enum SupervisorError {
    BadRpc              { call: &'static str, reason: Box<Term> },
    UnexpectedReply     { call: &'static str, term: Box<Term> },
    DecodeChild         { call: &'static str, got: TermDescription },
    MissingCountKey     { call: &'static str, key: &'static str },
    MalformedCountValue { call: &'static str, key: &'static str, got: TermDescription },
    ChildMutationFailed { call: &'static str, reason: ChildMutationReason },
}
```

`BadRpc` retains the peer's owned reason term verbatim.

The blocking wrapping (`erly-supervisor-blocking::SupervisorClientError`) re-surfaces
all six variants verbatim and adds four blocking-only variants (`Connect`,
`Adapter`, `RpcTimeout`, `NodeDown`). `From<SupervisorError>` lets blocking
methods `?`-propagate.

`TermDescription` is defined in `erly-etf` and re-exported from this
crate; it carries a lightweight shape description for error messages
without cloning sub-trees.

The former `RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012), so the encode path
cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same input always
   produces same output. No interior mutability, no I/O, no `Adapter`.
2. **`undefined` id passes through verbatim.** The `simple_one_for_one`
   wire shape uses the atom `undefined` for child ids. The decoder
   preserves it as `Term::Atom("undefined")`; it does not map it to
   `None` or treat it as an error. Callers needing to distinguish
   it from a named id should inspect the `Term` directly.
3. **Unknown count keys tolerated.** `count_children` decoders skip
   unknown keys; only missing required keys surface as errors.
4. **`{error, not_found}` -> `Ok(None)`.** `get_childspec` maps the
   not-found reply to `Ok(None)` rather than an error variant.
5. **ChildSpec is opaque at v0.1.** `parse_get_childspec_reply` returns
   the spec as `Term` without deep-parsing. Both map and tuple forms
   pass through unchanged.
6. **Typed child starts preserve arguments.** `ChildStart::args` encodes as
   the proper list in `{Module, Function, Args}`; non-empty start arguments
   are never replaced with `[]`.

### Re-exports

- `RpcEnvelope` (from `erly-rpc`) -- the return type of every encoder.
- `TermDescription` (from `erly-etf`) -- carried by `SupervisorError`
  decode variants.
- `Term` (from `erly-etf`), `Atom` and `Pid` (from `erly-symbols`) -- the
  wire vocabulary the encoders take and the typed shapes carry
  (`ChildSpec::id`, `Modules::List`, `sup_pid`). Re-exported at the crate
  root so a caller pattern-matching those shapes does not need
  `erly-etf` / `erly-symbols` as direct dependencies.

## Out of scope

### Out of domain

- **Blocking drive loop.** `SupervisorClient`, `connect`, `peer`, `close`,
  and the four blocking-only error variants live in
  `erly-supervisor-blocking`. ADR 0017 split that surface out so the
  sans-io property is preserved by construction.
  (`restart_child/2`, `terminate_child/2`, `delete_child/2`, and
  `start_child/2` ship in this crate under *Destructive verbs* above.)
- **Supervisor lifecycle.** `start_link/2,3`, `stop/1,3` are
  lifecycle operations, not queries.
- **Supervision tree walk.** Recursive `which_children` traversal across
  nested supervisor trees is live-tier composition out of scope for the
  codec. Design only when a caller profile surfaces.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation rule.
  Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **Legacy 6-tuple ChildSpec encoding via `ChildSpec::legacy(...)`.** The
  v0.1 typed builder emits map-form only (canonical since OTP-18; the
  same form `get_childspec/2` returns; `supervisor.erl` lines 2136-2154).
  The raw-Term encoder (`encode_start_child_call`) remains available for
  callers needing the legacy 6-tuple shape. *Engineering reason:* a typed
  legacy-tuple builder is speculative ergonomics -- no known caller
  needs it, and the raw-Term path is already available. *Trigger:* a
  caller that explicitly needs the typed builder for the 6-tuple shape.
- **`significant` flag on `ChildSpec`.** OTP's `child_spec()` map allows a
  `significant => boolean()` key (default `false`); when `true`, the child
  participates in automatic-shutdown semantics introduced in OTP-24. The v0.1
  `ChildSpec` builder omits this key. *Engineering reason:* the automatic-
  shutdown behaviour interacts with the supervisor flags (`auto_shutdown`
  on `init/1` return) -- shipping the child-side flag in isolation lets
  callers emit a wire-valid spec whose `significant => true` is ignored by
  a supervisor whose flags don't enable auto-shutdown. The complete shape
  pairs the child key with a supervisor-flags builder. The raw-Term path
  remains available for callers needing it now. *Trigger:* a caller
  needing the matching supervisor-flags surface (which the v0.1 codec does
  not yet model).
## Definition of done for v0.1

- All eight BIF encoders and the typed `start_child` helper return
  correctly-shaped `RpcEnvelope`s per the OTP source citations above.
- All eight decoders implemented: `which_children`, `count_children`,
  `get_childspec`, `get_callback_module`, `start_child`, `restart_child`,
  `terminate_child`, `delete_child`.
- `sup_local` and `sup_pid` helpers produce the expected wire terms.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover: `which_children` (empty, pid/restarting/
  undefined child states, worker/supervisor types, static/dynamic
  modules, simple_one_for_one undefined id, multiple entries in order,
  malformed shapes); `count_children` (happy path, all-zero, unknown
  extra key tolerated, each required key missing, nil reply);
  `get_childspec` (ok found, not_found, non-tuple reply, wrong tag,
  map-spec passthrough).
- Differential oracle (ADR 0008 + ADR 0017): committed. 14
  scenarios in `tests/fixtures/supervisor_oracle.toml`, generated
  by `cargo xtask gen-supervisor-oracle` against OTP 29.0.5.
  Covers all eight BIF decoders across their decoder branches:
  `which_children` (empty, worker running, terminated/undefined
  state, supervisor type), `count_children` (empty, one worker,
  terminated), `get_childspec` (found, not_found),
  `get_callback_module`, `start_child` (soo ok),
  `terminate_child` (ok), `delete_child` (ok), `restart_child`
  (ok). Tested in `tests/oracle.rs`.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`; same-layer
  DAG over `erly-rpc` per ADR 0009 (no `erly-erldist` dep -- the
  sans-io codec does not need it).
- All five workspace gates green.
- Scope-doc Status set to `ready`; roadmap at-a-glance row reflects
  the post-split pair and ADR 0017 reference.

## Trust model

Per-format crate tier. The decoders trust their input is the bytes of a
real OTP reply (delivered by an authenticated peer, via a
verified-cookie dist channel). Malformed bytes surface as
`SupervisorError::UnexpectedReply` or `DecodeChild`, not panics. No DoS
hardening, no adversarial-input expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of work each;
  live callers serialise many calls per session but the BIF round-trip
  dominates total cost. `which_children` on a busy supervisor with many
  children returns a list; decoding cost stays linear in the wire size.
  The decoder moves arbitrary child-id terms into the result, and
  `count_children` borrows proplist keys and values without per-entry
  string or term clones. Extracting a pid or module atom retains one
  shared-backing clone because `Term`'s stack-safe `Drop` prevents moving
  fields out of variants in safe Rust. The child-start decoders move
  opaque info and failure terms from owned replies, including whole
  malformed replies retained for diagnostics. `get_childspec` likewise
  moves the opaque map or legacy tuple from its owned success reply.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a
  workload that issues hundreds of `which_children` calls per second
  against a supervisor with hundreds of children, or a caller that
  needs sub-microsecond decode latency.

## Test strategy

- **Unit tests of encoders** (`tests/encoding.rs`): call `encode_*_call`
  and assert the `(module, function, args)` shape directly. Sans-io.
- **Unit tests of decoders** (`tests/decoding.rs`): construct reply
  `Term` values directly and call `parse_*_reply` functions; assert typed
  results and per-error-variant shape. Sans-io; no `Adapter`, no
  `SupervisorClient`.
- **Blocking-driven invariants** (in `erly-supervisor-blocking::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover lifecycle
  invariants and reply-shape envelopes for each BIF.
- **Real-OTP integration** (in `erly-supervisor-blocking::tests::realotp`):
  end-to-end against an `OtpFixture` ephemeral node querying `kernel_sup`.
  The `-blocking` crate inherits oracle discipline from this crate per
  ADR 0016 (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`): 14 scenarios in
  `tests/fixtures/supervisor_oracle.toml`, generated by
  `cargo xtask gen-supervisor-oracle` against the mise-pinned OTP.
  The probe compiles an inline supervisor callback module
  (`oracle_sup_cb`) and child worker (`oracle_child`) on the peer,
  starts a fresh supervisor per scenario, applies setup ops, and
  invokes each BIF via `rpc:call` to capture the raw reply with
  OTP exception-wrapping. Runs by default (no `#[ignore]` gate);
  committed bytes need no live OTP at test time.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`): 3
  proptest cases (256 each) covering the three BIF decoders:
  `which_children` (Vec<ChildInfo> over all ChildState/ChildType/
  ChildModules variant combinations), `count_children` (ChildCounts
  proplist), and `get_childspec` (Some(Term)/None for present/not_found).

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync` (pure
functions). Sans-io per ADR 0002 -- this crate is foundation-tier for
the `supervisor` codec.

## Open questions

1. **Cluster delegation.** `erly-cluster` does not currently expose
   supervisor verbs; the codec ships ready for that delegation when
   cluster's surface widens. Trigger is a `Session::which_children()` /
   `Session::count_children()` caller profile.
2. **`which_child/2` `BadRpc` payload is not pinned.** Calling a BIF
   absent on the peer raises `undef` server-side; OTP's `rpc:call/4`
   wraps that into `{badrpc, {'EXIT', {undef, _}}}`. The codec catches
   the envelope via `erly_rpc::take_badrpc_reason` in
   `crates/erly-supervisor/src/decoding.rs` (each `parse_*_reply`
   short-circuits before pattern-matching the success shape) and
   surfaces it as `SupervisorError::BadRpc { call, reason }`. Nobody
   has actually run `which_child/2` against an OTP-26 peer to pin the
   reason-payload shape. When multi-OTP fixture CI graduates to
   mandatory (per `docs/stewardship/multi-otp-fixtures.md`), the first
   regression test in the matrix should call `which_child/2` against
   an OTP-26 peer and pin the actual reason shape.

## Notes on design choices

- **`SupRef = Term`, not an enum.** All five `sup_ref()` forms are open;
  an enum would need a `Via(Term, Term)` arm and still accept arbitrary
  inner terms. Open `Term` is simpler and consistent with `Group = Term`
  in `erly-pg`. The two helpers (`sup_local`, `sup_pid`) cover the
  most common forms with named entry points.
- **`get_childspec` reply is opaque at v0.1.** `get_childspec/2` has
  always returned map-form ChildSpecs since OTP-18.0. The reply `Term`
  passes through unchanged; deep parsing of the returned spec is out of
  scope for the codec (a future `ChildSpec::decode` if a caller profile
  surfaces).
- **`ChildSpec::encode` emits map-form only.** Map-form is canonical since
  OTP-18 and is the form `get_childspec/2` returns. The legacy 6-tuple
  `child_spec()` input form is accepted by OTP for backward compat
  (`supervisor.erl` lines 2136-2154) but the typed builder does not need
  to model it; the raw-Term encoder covers that path.
- **`count_children` unknown-key tolerance.** Rejecting unknown keys
  would be brittle against new OTP versions that add counters. The four
  required keys are already guaranteed by the OTP source; tolerating
  extras costs nothing.
- **No `erly-erldist` dep.** The sans-io codec needs only
  `erly-symbols`, `erly-etf`, and `erly-rpc`. Same-layer DAG over
  `erly-rpc` per ADR 0009. The live sibling pulls in the dist stack.
