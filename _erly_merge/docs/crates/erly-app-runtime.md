# erly-app-runtime

Status: ready
Release: v0.1
Layer: 4 (direct deps: `erly-symbols`, `erly-etf`, `erly-rpc`;
`erly-erldist` is pulled transitively via `erly-rpc` and is not
named in this crate's `Cargo.toml`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`optional_applications` is OTP-24+ but absence on older peers
surfaces as a missing key, not an error)

## What this crate is

The sans-io codec for the OTP `application` module: both the
runtime-query surface and the application-lifecycle mutation
BIFs.

Query surface:

- `application:which_applications/0` -- running applications and
  their `{Name, Description, Vsn}` triples
- `application:loaded_applications/0` -- same wire shape, loaded
  set
- `application:get_all_env/1` -- the full environment proplist
  for one application
- `application:get_all_key/1` -- the full application-spec key
  set for one application
- `application:get_application/1` -- the application name a pid
  or module belongs to (pid form via group leader; module form
  via `.app` resource declaration)
- `application:get_key/2` -- one application-spec key looked up
  by name

Mutation surface:

- `application:load/1` -- load an application spec (name form
  only; see *Deferred*)
- `application:unload/1`
- `application:start/1,2`
- `application:ensure_started/1,2`
- `application:stop/1`
- `application:ensure_all_started/1,2,3`
- `application:permit/2`
- `application:set_env/1,2,3,4`
- `application:unset_env/2,3`

This crate owns the wire encoders, the reply decoders, the
typed reply shapes, the typed key enum, and the codec error
type. Pure functions over `erly_etf::Term`; no I/O, no
connection management, no `Adapter`.

**Codec-vs-`erly-app-control` boundary.** A future `erly-app-control`
is a planned Layer 8 local host (the application controller
running as a `NodeSubstrate` participant), not a remote-RPC codec.
Even once it exists, the remote-RPC mutation BIFs in this list
(calling `application:start/1` on a peer over dist) stay in this
codec: same OTP module, same RPC-codec shape as the query BIFs
already here. Per `docs/stewardship/scope-and-completeness.md`
"BIF codec completeness," splitting same-shape mutations into a
hypothetical `-control` sibling is the recurring failure mode this
crate deliberately avoids.

Two caller profiles compose against this surface:

- **Live**: `erly-app-runtime-blocking::AppRuntimeClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives
  the RPC round trip, and feeds the reply through these
  decoders. Tool builders that want a synchronous client use
  that crate.
- **Sans-io**: `erly-cluster::app` calls these encoders + a
  `ReplyParser` wrapped around these decoders to build its own
  `(PendingId, DistMessage, ReplyParser<T>)` triple, letting the
  caller drive the round trip. Tool builders that need to
  multiplex RPC with trace events use that path.

ADR 0017 split this crate from a previously-conflated shape
(codec + live client in one layer-5 crate) so the sans-io
property of callers like `erly-cluster` is preserved by
construction at the dep-graph level.

References:

- `~/github/erlang/otp/lib/kernel/src/application.erl`:
  - `which_applications/0` spec lines 710-727
  - `loaded_applications/0` spec lines 746-749
  - `get_all_env/1` spec lines 948-953
  - `get_all_key/1` spec lines 996-1002
  - `get_application/1` spec and clauses lines 1017-1029
  - `get_key/2` spec lines 972-980
  - `load/1` spec lines 210-213, clause 215-216
  - `load/2` spec lines 255-263, clause 265-266 (deferred)
  - `unload/1` spec lines 289-291, clause 293-294
  - `start/1` spec lines 485-487, clause 489-490
  - `start/2` spec lines 538-541, clause 543
  - `ensure_started/1` spec lines 566-568, clause 570-571
  - `ensure_started/2` spec lines 578-581, clause 583
  - `ensure_all_started/1` spec lines 300-303, clause 304-305
  - `ensure_all_started/2` spec lines 310-314, clause 315-316
  - `ensure_all_started/3` spec lines 344-349, clause 350-352
    (OTP 26.0+)
  - `takeover/2` spec lines 625-628, clause 630-631 (deferred)
  - `permit/2` spec lines 659-662, clause 664-677
  - `stop/1` spec lines 702-704, clause 706-707
  - `set_env/1` spec lines 762-765, clause 767-768
  - `set_env/2` spec lines 799-803, clause 805-809
  - `set_env/3` spec lines 812-815, clause 817-818
  - `set_env/4` spec lines 844-848, clauses 850-855
  - `unset_env/2` spec lines 858-860, clause 862-863
  - `unset_env/3` spec lines 884-887, clauses 889-894
- `~/github/erlang/otp/lib/kernel/src/application_controller.erl`:
  - `maxP`/`maxT` wire-atom shape lines 387-390
  - `maybe_load_application/2`: `{error, {already_loaded, App}}`
    at line 1345 (function starts line 1342)
  - `handle_call({unload_application, ...})`: `{error, {not_loaded,
    App}}` at line 692, `{error, {running, App}}` at line 684
    (function starts line 682)
  - `check_start_cond/4`: `{error, {already_started, App}}` at
    line 1400, `{error, {not_loaded, App}}` at line 1409
    (function starts line 1392)
- `~/github/erlang/otp/lib/kernel/doc/references/app.md` --
  canonical reference for the `.app` resource catalogue.

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF. Each returns an RpcEnvelope that the
// caller hands to erly_rpc::Rpc::call.
pub fn encode_which_applications_call() -> RpcEnvelope;
pub fn encode_which_applications_with_timeout_call(timeout: AppTimeout) -> RpcEnvelope;
pub fn encode_loaded_applications_call() -> RpcEnvelope;
pub fn encode_get_all_env_call(app: Atom) -> RpcEnvelope;
pub fn encode_get_all_key_call(app: Atom) -> RpcEnvelope;
pub fn encode_get_application_call(arg: PidOrModule) -> RpcEnvelope;
pub fn encode_get_key_call(app: Atom, key: ApplicationKey) -> RpcEnvelope;

// Mutation encoders.
pub fn encode_load_call(app: Atom) -> RpcEnvelope;
pub fn encode_unload_call(app: Atom) -> RpcEnvelope;
pub fn encode_start_call(app: Atom) -> RpcEnvelope;
pub fn encode_start_with_type_call(app: Atom, restart_type: RestartType) -> RpcEnvelope;
pub fn encode_stop_call(app: Atom) -> RpcEnvelope;
pub fn encode_ensure_started_call(app: Atom) -> RpcEnvelope;
pub fn encode_ensure_started_with_type_call(app: Atom, restart_type: RestartType) -> RpcEnvelope;
pub fn encode_ensure_all_started_call(apps: AppsArg) -> RpcEnvelope;
pub fn encode_ensure_all_started_with_type_call(apps: AppsArg, restart_type: RestartType) -> RpcEnvelope;
pub fn encode_ensure_all_started_with_mode_call(apps: AppsArg, restart_type: RestartType, mode: StartMode) -> RpcEnvelope;
pub fn encode_permit_call(app: Atom, permission: bool) -> RpcEnvelope;
pub fn encode_set_env_call(config: Vec<AppEnv>) -> RpcEnvelope;
pub fn encode_set_env_with_opts_call(config: Vec<AppEnv>, opts: SetEnvOpts) -> RpcEnvelope;
pub fn encode_set_env_kv_call(app: Atom, key: Atom, val: Term) -> RpcEnvelope;
pub fn encode_set_env_kv_with_opts_call(app: Atom, key: Atom, val: Term, opts: SetEnvOpts) -> RpcEnvelope;
pub fn encode_unset_env_call(app: Atom, key: Atom) -> RpcEnvelope;
pub fn encode_unset_env_with_opts_call(app: Atom, key: Atom, opts: SetEnvOpts) -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

/// Timeout for `application:which_applications/1`. Passed to the
/// `application_controller` gen_server call as its internal deadline.
pub enum AppTimeout {
    /// A finite timeout in milliseconds.
    Millis(u32),
    /// The atom `infinity` -- no internal AC deadline.
    Infinity,
}

// Decoders -- one per reply shape. Take the raw Term that came
// back from rpc:call plus a label for error messages.
pub fn parse_which_applications_reply(
    term: Term, call: &'static str,
) -> Result<Vec<ApplicationEntry>, AppRuntimeError>;

pub fn parse_loaded_applications_reply(
    term: Term, call: &'static str,
) -> Result<Vec<ApplicationEntry>, AppRuntimeError>;

pub fn parse_get_all_env_reply(
    term: Term, call: &'static str,
) -> Result<Vec<(Atom, Term)>, AppRuntimeError>;

pub fn parse_get_all_key_reply(
    term: Term, call: &'static str,
) -> Result<Option<AppKeys>, AppRuntimeError>;

pub fn parse_get_application_reply(
    term: Term, call: &'static str,
) -> Result<Option<Atom>, AppRuntimeError>;

pub fn parse_get_key_reply(
    term: Term, key: ApplicationKey, call: &'static str,
) -> Result<Option<ApplicationKeyValue>, AppRuntimeError>;

// Mutation decoders -- shared across BIFs whose OTP spec has the same
// reply shape.
pub fn parse_mutation_reply(
    term: Term, call: &'static str,
) -> Result<(), AppRuntimeError>; // 'ok' | {'error', Reason}: load, unload,
                                   // start(/2), stop, ensure_started(/2), permit

pub fn parse_ok_reply(
    term: Term, call: &'static str,
) -> Result<(), AppRuntimeError>; // bare 'ok': set_env(/2/3/4), unset_env(/3)

pub fn parse_ensure_all_started_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Atom>, AppRuntimeError>; // {ok, Started} | {error, {AppName, Reason}}
```

The same `parse_which_applications_reply` decoder serves
`loaded_applications/0` -- the wire shape is identical (per
the OTP spec). `parse_mutation_reply` serves every `'ok' |
{'error', Reason}`-shaped mutation BIF; `parse_ok_reply` serves
every bare-`'ok'`-shaped one (`set_env`/`unset_env`, whose OTP
spec type has no `{error, _}` arm -- a validation failure raises
`erlang:error/2` on the peer, surfacing as `BadRpc` rather than a
value this decoder sees). Encoder coverage is full and per-BIF.

### ApplicationEntry

```text
pub struct ApplicationEntry {
    pub name: Atom,
    pub description: String,
    pub version: String,
}
```

Wire shape: `{Name, Description, Vsn}` where `Description` and
`Vsn` arrive as charlists (list of Unicode codepoints) or
binaries. `decode_string` handles both forms; charlist elements
may exceed Latin-1 (Erlang `string() :: [char()]`).

### PidOrModule

```text
pub enum PidOrModule {
    Pid(Pid),
    Module(Atom),
}
```

Argument type for `encode_get_application_call`. OTP's
`application:get_application/1` has two distinct clauses:
`when is_pid(Pid)` (looks up via group leader) and
`when is_atom(Module)` (looks up via the `.app` resource
declaration). `PidOrModule` maps each clause to a variant;
the encoder places the inner value in the args list at the
correct position per clause.

Reference: `lib/kernel/src/application.erl` lines 1017-1029.

### Mutation argument types

```text
pub enum RestartType { Temporary, Transient, Permanent }

pub enum StartMode { Serial, Concurrent }  // ensure_all_started/3, OTP 26.0+

pub enum AppsArg {
    One(Atom),       // wire: bare atom
    Many(Vec<Atom>), // wire: proper list
}

pub struct SetEnvOpts {
    pub timeout: Option<AppTimeout>,   // {timeout, timeout()}
    pub persistent: Option<bool>,      // {persistent, boolean()}
}

pub struct AppEnv {
    pub application: Atom,
    pub env: Vec<(Atom, Term)>,
}
```

`RestartType` maps to OTP's `restart_type()` (`temporary |
transient | permanent`); used by `start/2`, `ensure_started/2`,
and `ensure_all_started/2,3`.

`AppsArg` models `ensure_all_started`'s `Applications :: atom() |
[atom()]` argument. Either wire form is valid per the OTP spec;
`One` avoids allocating a one-element `Vec` for the common
single-app case.

`SetEnvOpts` is shared by `set_env/2`, `set_env/4`, and
`unset_env/3`. Each field is independently optional; an absent
field is omitted from the wire proplist so the peer applies its
own default (`timeout`: 5000 ms standard gen_server call;
`persistent`: `false`). `Opts` is always sent in proplist form,
which matches the `is_list(Opts)` clause in OTP's arity-4 /
arity-3 sugar dispatch (`application.erl:854-855`,
`:893-894`) regardless of the bare-timeout sugar shorthand a
direct Erlang caller could also use -- this codec targets the
proplist clause directly rather than replicating the sugar.

`AppEnv` is one `{Application, Env}` entry in the `Config` list
argument to `set_env/1,2`.

### ApplicationKey enum

The closed set of well-known application-spec keys per the OTP
`.app` resource catalogue:

```text
pub enum ApplicationKey {
    Description,           // string()
    Vsn,                   // string()
    Id,                    // string()
    Modules,               // [atom()]
    MaxP,                  // integer() | infinity  (wire atom: `maxP`)
    MaxT,                  // integer() | infinity  (wire atom: `maxT`)
    Registered,            // [atom()]
    IncludedApplications,  // [atom()]
    OptionalApplications,  // [atom()]  (OTP-26+)
    Applications,          // [atom()]
    Env,                   // [{atom(), term()}]
    Mod,                   // [] | {atom(), term()}
    StartPhases,           // undefined | [{atom(), term()}]
}
```

`maxP` / `maxT` are camelCase per
`application_controller.erl:387-390`; variant names CamelCase
the wire form. Long-tail / vendor keys land in `AppKeys::other`
from `get_all_key`; closed-typing them would require enumerating
an open-ended vendor space, which is speculative.

`runtime_dependencies` is parsed by `systools` from the `.app`
source but is not stored in the application controller's ETS
state, so `get_all_key/1` will not return it. To inspect that
property, consume the `.app` resource via `erly-app-resource`.

### ApplicationKeyValue / AppKeys / IntegerOrInfinity / ModCallback / StartPhase

```text
pub enum ApplicationKeyValue {
    String(String),
    AtomList(Vec<Atom>),
    IntegerOrInfinity(IntegerOrInfinity),
    Env(Vec<(Atom, Term)>),
    Mod(Option<ModCallback>),
    StartPhases(Option<Vec<StartPhase>>),
}

pub enum IntegerOrInfinity { Integer(i64), Infinity }

pub struct ModCallback { pub module: Atom, pub args: Term }
pub struct StartPhase  { pub phase:  Atom, pub args: Term }

pub struct AppKeys {
    pub description: Option<String>,
    pub vsn: Option<String>,
    pub id: Option<String>,
    pub modules: Option<Vec<Atom>>,
    pub max_p: Option<IntegerOrInfinity>,
    pub max_t: Option<IntegerOrInfinity>,
    pub registered: Option<Vec<Atom>>,
    pub included_applications: Option<Vec<Atom>>,
    pub optional_applications: Option<Vec<Atom>>,
    pub applications: Option<Vec<Atom>>,
    pub env: Option<Vec<(Atom, Term)>>,
    pub mod_callback: Option<Option<ModCallback>>,
    pub start_phases: Option<Option<Vec<StartPhase>>>,
    pub other: Vec<(Atom, Term)>,
}
```

`mod_callback` and `start_phases` carry `Option<Option<...>>`:
the outer `Option` distinguishes "not present in the reply"
from the inner `Option`'s "present but degenerate"
(`mod_callback`: `{mod, []}` library-shape; `start_phases`:
literal atom `undefined`).

`ModCallback` and `StartPhase` mirror `erly-app-resource`'s
shapes (without the `Vsn` directive complexity, which is a
source-file concern). The duplicate type-shape is deliberate:
the live runtime carries simpler values (rebar3 has already
resolved any directives), so a thinner mirror keeps both crates
single-purpose.

### Error type

```text
pub enum AppRuntimeError {
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeKey {
        call: &'static str,
        key: ErrorKey,
        got: TermDescription,
    },
    MutationFailed {
        call: &'static str,
        reason: Box<Term>,       // 'error' payload, verbatim (open Reason shape)
    },
    EnsureAllStartedFailed {
        call: &'static str,
        app: Atom,                // the dependency that failed to start
        reason: Box<Term>,
    },
}

pub enum ErrorKey {
    WhichApplications,
    GetAllEnv,
    GetAllKey(ApplicationKey),       // which spec-key decode failed
    GetAllKeyShape,                  // outer {ok, [...]} / undefined shape
    GetApplication,
    GetKey(ApplicationKey),
    EnsureAllStarted,                // Started-list / {AppName, Reason} shape
}
```

`MutationFailed` carries the `{error, Reason}` payload from any
`'ok' | {'error', Reason}`-shaped mutation BIF verbatim, boxed.
`Reason` is `term()` in every covered mutation's OTP spec, not a
small closed set (`{already_loaded, Name}`, `{not_started, App}`,
`{bad_application, App}`, and other shapes all occur in practice),
so it is not typed further into a per-reason enum -- unlike
`erly-supervisor`'s `ChildMutationReason`, whose OTP contract
documents a genuinely closed reason set.

`EnsureAllStartedFailed` is the same shape specialised for
`ensure_all_started`'s `{error, {AppName, Reason}}` envelope,
which additionally names which dependency failed.

The live wrapping (`erly-app-runtime-blocking::AppRuntimeClientError`)
re-surfaces these five variants verbatim and adds five live-only
variants (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
`ZeroCreation`). `From<AppRuntimeError> for AppRuntimeClientError`
lets live methods `?`-propagate.

The former `RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012), so the encode
path cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same
   input always produces same output. No interior mutability,
   no I/O, no `Adapter` state.
2. **`undefined` is `Ok(None)`, not an error.** The
   `application` BIFs use the literal atom `undefined` to mean
   "not loaded / not present / not in any application."
   Decoders translate to `Ok(None)`; they do not surface
   `undefined` as a decode error.
3. **Unknown spec-keys are preserved.** `parse_get_all_key_reply`
   walks the reply's proplist; keys not in the typed enum flow
   into `AppKeys::other` so the source is faithfully preserved.
4. **String decoding rejects invalid Unicode scalar values (no surrogates).**
   Erlang `string() :: [char()]` is not restricted to Latin-1, but OTP's
   `char()` type permits surrogates (0xD800-0xDFFF) while Rust's
   `char::from_u32` rejects them. Charlist elements outside the valid
   scalar-value range surface a typed decode error; the Rust pipeline does
   not silently drop or substitute surrogate codepoints. Binary strings
   must be valid UTF-8; malformed bytes surface a typed decode error rather
   than being substituted with U+FFFD replacement characters.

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

- **Live drive loop.** `AppRuntimeClient`, `connect`, `peer`,
  `close`, and the five live-only error variants live in
  `erly-app-runtime-blocking`. ADR 0017 split that surface out so
  the sans-io property is preserved by construction.
- **`get_supervisor/1`.** The supervisor-root pid lookup
  belongs next to `erly-cluster::app::supervision_tree` -- it
  walks into supervision-tree introspection, which is owned
  there.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule. Sans-io foundation tier; no runtime, no log calls.

### Deferred (with engineering reason)

- **`info/0`.** OTP spec leaves the return type unspecified
  ("the actual returned value is not documented and may change
  between releases"). *Engineering reason:* typing a value
  whose shape OTP explicitly does not promise commits the
  scope doc to a shape that may drift across OTP versions.
  Deferred until OTP pins the shape or a concrete wire-shape
  fixture makes the per-version decoder maintenance cost
  worth bearing.
- **`Custom(Atom)` escape hatch for `get_key`.** A vendor-key
  variant on `ApplicationKey` that takes an arbitrary atom and
  returns the raw `Term`. *Engineering reason:* the typed enum
  covers the OTP catalogue; vendor extensions live in
  `AppKeys::other` already (no escape hatch needed for
  `get_all_key`). A `Custom(Atom)` variant is speculative
  ergonomics: the `get_all_key` + `other` path already provides
  access to vendor keys; the convenience of a single-`get_key`
  call for a vendor name does not clear the bar for widening
  the typed enum at v0.1.
- **`load/1,2`'s raw `AppSpec` tuple form.** `load/1`'s
  `AppDescr :: Application | AppSpec` union only ships the
  `Application :: atom()` arm (load-by-name from the peer's code
  path); the `application_spec()` tuple form (an inline `.app`
  resource -- see `lib/kernel/doc/references/app.md`) is not
  modeled. *Engineering reason:* this scope doc's own design note
  on `ModCallback` / `StartPhase` establishes the precedent that
  this crate deliberately keeps a *thinner, independent* mirror of
  `erly-app-resource`'s shapes rather than taking a cross-crate
  dependency on them, so both crates stay single-purpose. The full
  `application_spec()` tuple is a large, order-sensitive,
  multi-key structure -- effectively all of `erly-app-resource::App`
  re-modeled as an encode-side type -- for a use case (constructing
  and loading an application spec inline, entirely without a `.app`
  file on the target's code path) that is a rare dynamic-hot-load
  pattern, not the mainstream "load an application that is already
  installed on the peer" case the atom form covers. Revisit if a
  concrete tool-builder need for inline spec loading surfaces.
- **`load/2`'s distributed-`Nodes` form and `takeover/2`.** Both
  exclusively serve OTP's legacy "distributed application"
  subsystem (`dist_ac`): `load/2`'s `Distributed :: {Application,
  Nodes} | {Application, Time, Nodes} | 'default'` argument
  (`Nodes :: [node() | tuple_of(node())]`, a nested node-group
  priority-list union with no other user in this codec) configures
  automatic multi-node failover, and `takeover/2` only has meaning
  for an application loaded through that path. *Engineering
  reason:* modeling the `Nodes` union type is a one-off investment
  for a legacy, rarely used mechanism (OTP's own docs frame
  distributed applications as a specialised, largely superseded
  clustering pattern); bundling it in now would also require
  deciding whether "distributed application" node-selection
  semantics belong in this crate or alongside `erly-cluster`'s own
  node-selection domain -- an unresolved architecture question,
  not a shape this crate should guess at. Revisit if distributed-
  application support becomes a named goal.

## Definition of done for v0.1

- All query encoders and all mutation encoders return
  correctly-shaped `RpcEnvelope`s per the OTP source citations
  above.
- All query decoders implemented; per-key value decoders cover
  every `ApplicationKey` variant. All mutation decoders
  (`parse_mutation_reply`, `parse_ok_reply`,
  `parse_ensure_all_started_reply`) implemented, `is_badrpc`
  checked first in every decoder per the workspace-wide
  discipline.
- `parse_*_reply` unit tests cover happy + malformed + badrpc
  paths per decoder (`tests/decoding.rs`).
- Encoder unit tests pin the module / function / args shape for
  every encoder, including the `AppsArg` bare-atom-vs-list
  branches and the `SetEnvOpts` present-vs-absent-field encoding
  (`tests/encoding.rs`).
- Differential oracle (ADR 0008 + ADR 0017): committed. 27
  scenarios covering all distinct decoder branches -- the 14
  query-side branches (`which_applications`,
  `loaded_applications`, `get_all_env` known/unknown,
  `get_all_key` known/unknown, `get_application` module-form,
  `get_key` per String/AtomList/Env/Mod branches, `get_key`
  undefined-app) plus 13 mutation-side branches
  (`parse_mutation_reply` ok and `MutationFailed` --
  `already_loaded` / `not_loaded` reasons --,
  `parse_ensure_all_started_reply` ok and
  `EnsureAllStartedFailed`, `parse_ok_reply` ok) driven against
  the real `sasl` application through an explicit
  load -> start -> stop -> unload -> reload lifecycle. Generated
  by `cargo xtask gen-app-runtime-oracle`; committed at
  `crates/erly-app-runtime/tests/fixtures/
  app_runtime_oracle.toml`.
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
as `AppRuntimeError::UnexpectedReply` or
`AppRuntimeError::DecodeKey`, not panics. No DoS hardening, no
adversarial-input expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of
  work each; live callers serialize many calls per session
  but the BIF round-trip dominates total cost.
- **Budget.** "Don't be embarrassing." No bench earned.
  Decoders consume owned replies and drain tuple/list containers
  so arbitrary `Term` payloads move into typed results and errors
  without deep-cloning their trees.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of application-runtime
  queries per second.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `AppRuntimeClient`.
- **Unit tests of encoders** (`tests/encoding.rs`, 56 tests): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly, including the mutation encoders' `RestartType`
  / `StartMode` / `AppsArg` bare-atom-vs-list / `SetEnvOpts`
  present-vs-absent-field encoding. Sans-io.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`,
  11 tests): generative structural and reply-side assertions.
  Encoder structural: `which_applications` (no-arg mf check),
  `which_applications_with_timeout` (full u32 Millis range,
  Integer/BigInt encoding paths), `get_all_env` (arbitrary app
  atom), `get_key` (all 13 ApplicationKey variants x arbitrary
  app atom), `get_application` Pid-branch, `start_with_type`
  (all `RestartType` variants x arbitrary app atom), and
  `ensure_all_started` (`AppsArg::One`/`Many` branches). Decoder
  round-trips: `parse_which_applications_reply`
  (Vec<ApplicationEntry> with arbitrary names/descriptions/
  versions via binary encoding), `parse_get_all_env_reply`
  (Vec<(Atom, Term)> proplist), `parse_get_application_reply`
  (Some(Atom) and None / undefined paths), and
  `parse_ensure_all_started_reply` (arbitrary `Vec<Atom>` Started
  list).
- **Inline decoder tests** (`src/decoding.rs`, 34 tests): per-`parse_*_reply`
  function unit cases, including the `None`-from-`undefined` return path,
  the `Option<Option<T>>` shape for `mod_callback` / `start_phases`, and
  the mutation decoders' ok / `MutationFailed` / `EnsureAllStartedFailed` /
  malformed-shape branches. These are the most specific coverage for
  boundary cases that the oracle fixtures exercise only end-to-end.
- **Inline error tests** (`src/error.rs`, 10 tests): per-`AppRuntimeError`
  variant construction and `Display` / `From` impl coverage.
- **Inline type tests** (`src/types.rs`, 8 tests): `ApplicationKey` variant
  accessor correctness; `AppKeys` field-presence round-trips;
  `RestartType` / `StartMode` atom-name mapping; `SetEnvOpts` default;
  `AppsArg` variant distinctness.
- **Live-driven invariants** (in `erly-app-runtime-blocking::
  tests::lifecycle` / `reply_unwrapping`, and
  `erly-app-runtime-tokio::tests::reply_unwrapping`): mock-adapter
  tests cover lifecycle invariants (reentrant in sequence, no
  extra envelopes on drop) and reply-shape envelopes (`undefined`
  vs `{ok, _}` for queries; ok vs `MutationFailed` /
  `EnsureAllStartedFailed` for mutations) for each BIF. These
  belong with the live clients; the codec tests here are
  pure-function unit tests.
- **Real-OTP integration** (in `erly-app-runtime-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. The `-blocking` crate inherits oracle discipline per
  ADR 0016 (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`,
  `tests/fixtures/app_runtime_oracle.toml`): 27 scenarios
  generated by `cargo xtask gen-app-runtime-oracle` against
  OTP 29.0.5. The probe loads a synthetic `oracle_app` with
  controlled catalogue values for the 14 query scenarios and
  calls each query BIF via `rpc:call`; the 13 mutation scenarios
  drive the real `sasl` application through an explicit
  load -> start -> stop -> unload -> reload lifecycle so each
  scenario's precondition is the previous scenario's
  postcondition. The Rust test decodes the captured hex bytes and
  asserts typed results against known inputs. Covers all distinct
  decoder branches: `Vec<ApplicationEntry>` wire shape
  (which/loaded applications); empty-vs-populated proplist
  (`get_all_env`); `Some(AppKeys)` vs `None` (`get_all_key`);
  module-to-application lookup (`get_application`); per-key
  `ApplicationKeyValue` variants (String, AtomList, Env, Mod);
  `undefined`-app `None` return from `get_key`;
  `parse_mutation_reply` ok and `MutationFailed`
  (`already_loaded` / `not_loaded` reasons, grep-verified against
  `application_controller.erl`); `parse_ensure_all_started_reply`
  ok (`Started` list containing `sasl`) and `EnsureAllStartedFailed`
  (unknown app); `parse_ok_reply` ok (`set_env`/`unset_env`).

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync`
(pure functions). `!Send + Sync` constraints belong to the
live client. Sans-io per ADR 0002 -- this crate is
foundation-tier for the application-BIF codec.

## Open questions

1. **`Custom(Atom)` escape hatch.** See *Deferred*. Speculative
   ergonomics; the `get_all_key` + `other` path already covers
   vendor keys. Not needed for v0.1 completeness.

## Notes on design choices

- **Closed `ApplicationKey` enum at v0.1.** Thirteen typed
  variants cover the OTP `.app` resource catalogue. Vendor /
  long-tail keys land in `AppKeys::other` from `get_all_key`
  without forcing the caller through an escape hatch.
- **`Option<Option<T>>` for `mod_callback` / `start_phases`.**
  The outer `Option` is "not present in the reply"; the inner
  `Option` is "present but degenerate." Two distinct
  observable states; flattening them would lose information
  the OTP wire carries.
- **Re-export sans-io types from `-live`.** Live-client
  callers do not need a direct dep on this crate just to
  name `ApplicationEntry` etc. -- the `-live` sibling
  re-exports per ADR 0017's API-stability commitment.
- **Two shared mutation decoders, not one per BIF.** Every
  covered mutation BIF's OTP spec falls into exactly one of two
  reply shapes: `'ok' | {'error', Reason}` (`parse_mutation_reply`)
  or bare `'ok'` (`parse_ok_reply`). Splitting these into one
  decoder function per BIF (as the query surface does, since each
  query has a genuinely distinct reply shape) would duplicate the
  same match arms nine-plus times for no typing benefit; the
  `call: &'static str` parameter already gives each call site its
  own error-message label, matching the `parse_which_applications_reply`
  /  `loaded_applications` precedent of one decoder serving
  multiple BIFs with an identical wire shape.
- **`MutationFailed` carries a raw `Box<Term>`, not a typed reason
  enum.** Unlike `erly-supervisor`'s `ChildMutationReason` (a
  closed set documented in `supervisor.erl`'s `startchild_ret()`
  type), the mutation BIFs' `Reason` is `term()` in every OTP spec
  covered here, and the reasons actually observed in
  `application_controller.erl` span multiple unrelated shapes
  (`{already_loaded, Name}`, `{not_loaded, Name}`,
  `{already_started, Name}`, `{not_started, Name}`, and others).
  Typing an open set would either be incomplete (missing reasons
  surface as a decode error, contradicting the "preserve the
  source" principle) or degenerate into an `Other(Term)` catch-all
  that provides no more information than the raw term already
  does. Carrying `Box<Term>` verbatim is the honest shape.
- **`AppsArg::One` encodes as a bare atom, not `[atom()]`.** OTP's
  `ensure_all_started(Application)` spec accepts `atom() |
  [atom()]` directly (`application.erl:300-303`); the arity-3
  implementation's `is_atom(Application)` guard clause
  (`:350-351`) wraps a bare atom into a one-element list
  internally. Sending the bare atom avoids an unnecessary
  allocation for the common single-app case and matches the OTP
  source's own preferred shape for that call pattern.
