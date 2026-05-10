# rizer-app-runtime

Status: ready
Release: v0.1
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`, `rizer-erldist-blocking`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`optional_applications` is OTP-26+ but absence on older peers
surfaces as a missing key, not an error)

## What this crate is

A typed live wrapper over the runtime-only-query surface of the
OTP `application` module:

- `application:which_applications/0` -- running applications and
  their `{Name, Description, Vsn}` triples
- `application:get_all_env/1` -- the full environment proplist
  for one application
- `application:get_all_key/1` -- the full application-spec key
  set for one application
- `application:get_application/1` -- the application name a pid
  belongs to (via its group leader)
- `application:get_key/2` -- one application-spec key looked up
  by name

A tool builder calls `AppRuntimeLive::which_applications()` /
`get_all_env(app)` / `get_all_key(app)` / `get_application(pid)`
/ `get_key(app, key)` and gets back typed values -- without
hand-assembling RPC envelopes or per-key term decoding.

The component pieces already exist:

- `rizer-rpc` builds `rpc:call` envelopes targeting the
  `application` and `application_controller` modules.
- `rizer-erldist-blocking` carries those envelopes over the dist
  channel.

What this crate adds is the glue: a closed enum for the
well-known application-spec keys, per-key return-shape decoders,
and a connection type that owns the dist control plane across
many sequential queries.

This is the third runtime-only-query phase-9.5 crate (after
`rizer-process-info` and `rizer-system-info`); it follows the
same template almost unchanged: the `Adapter` trait,
`connect` / `peer` / `close` lifecycle, the same error-variant
taxonomy, and `_internals` exposure of encoders for golden-ETF
testing.

References:

- `~/github/erlang/otp/lib/kernel/src/application.erl`:
  - `which_applications/0` spec lines 710-727
  - `get_all_env/1` spec lines 948-953
  - `get_all_key/1` spec lines 996-1002
  - `get_application/1` spec lines 1017-1024
  - `get_key/2` spec lines 972-980
- `~/github/erlang/otp/lib/kernel/src/application_controller.erl`
  is where the BIF-side state lives; `which_applications` /
  `get_all_env` / `get_all_key` / `get_application` / `get_key`
  all route through the application_controller gen_server.
- `rizer-cluster::app` (`crates/rizer-cluster/src/app.rs`) is
  prior art: it ships `which_applications` /
  `loaded_applications` / `supervision_tree` /
  `application_master` in a sans-io shape for the
  cluster-toolkit consumer profile. The `ApplicationEntry`
  shape is borrowed wholesale; consolidation with cluster's
  `app` module is tracked in *Open questions* below.
- `rizer-app-resource::App` (`crates/rizer-app-resource/src/types.rs`)
  is the static-file analogue: a typed view of `.app` /
  `.app.src` resource files. This crate produces the same key
  shapes via the live runtime instead of disk reads. Where
  shapes overlap (`Vsn`, `ModCallback`, `StartPhase`), this
  crate uses simpler runtime-shaped types -- rebar3 directive
  parsing belongs to the source-file analyser, not the
  runtime wrapper.

Tool builders reach for this crate when they need:

- A cluster explorer that displays which applications are
  running on a peer node at what versions, plus per-app
  environment for deploy diffs.
- A pre-deploy probe that confirms an application named in a
  release is loaded on a target before triggering HCR:
  `get_key(App, Vsn)` on the live node paired with the
  release's expected `vsn` from `rizer-release`.
- A diagnostic that maps a misbehaving pid back to its owning
  application (`get_application(pid)` -- one step in a
  "who owns this process?" trace).
- An audit that diffs `get_all_env` against checked-in
  `sys.config` to spot drift.

## Scope

A single connection type with the application BIF wrappers, key
enum, typed result shapes, and a typed error.

### Crate-wide shape

```text
pub struct AppRuntimeLive<A: Adapter = DistConnection> { /* private */ }

impl AppRuntimeLive<DistConnection> {
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, AppRuntimeLiveError>;
}

impl<A: Adapter> AppRuntimeLive<A> {
    /// `application:which_applications/0`.
    pub fn which_applications(
        &mut self,
    ) -> Result<Vec<ApplicationEntry>, AppRuntimeLiveError>;

    /// `application:get_all_env(App)` -- full environment proplist.
    /// Returns `[]` when the application is not loaded; the BIF
    /// does not distinguish "not loaded" from "no env" at this
    /// surface.
    pub fn get_all_env(
        &mut self,
        app: Atom,
    ) -> Result<Vec<(Atom, Term)>, AppRuntimeLiveError>;

    /// `application:get_all_key(App)` -- full application-spec keys.
    /// `Ok(None)` = atom `undefined` (application not loaded).
    /// `Ok(Some(keys))` = `{ok, [{Key, Val}, ...]}` decoded.
    pub fn get_all_key(
        &mut self,
        app: Atom,
    ) -> Result<Option<AppKeys>, AppRuntimeLiveError>;

    /// `application:get_application(Pid)` -- the application the
    /// pid's group leader belongs to.
    /// `Ok(None)` = atom `undefined` (pid not in any application).
    /// `Ok(Some(name))` = `{ok, Name}`.
    pub fn get_application(
        &mut self,
        pid: Pid,
    ) -> Result<Option<Atom>, AppRuntimeLiveError>;

    /// `application:get_key(App, Key)` -- one typed key.
    /// `Ok(None)` = atom `undefined` (app not loaded or key absent).
    /// `Ok(Some(value))` = `{ok, Value}` decoded per key.
    pub fn get_key(
        &mut self,
        app: Atom,
        key: ApplicationKey,
    ) -> Result<Option<ApplicationKeyValue>, AppRuntimeLiveError>;

    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);
}
```

### ApplicationEntry

Shared with `rizer-cluster::app`. One entry from
`which_applications/0`.

```text
pub struct ApplicationEntry {
    pub name: Atom,
    pub description: String,
    pub version: String,
}
```

Wire shape: `{Name, Description, Vsn}` where `Description` and
`Vsn` arrive as charlists (list of integers) or binaries.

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
    Mod,                   // [] | {atom(), [term()]}
    StartPhases,           // undefined | [{atom(), [term()]}]
}
```

The wire-atom for each variant matches the OTP source verbatim.
Most multi-word keys are underscore-cased
(`start_phases` / `included_applications` / `optional_applications`);
`maxP` and `maxT` are camelCase per the OTP `.app` resource
catalogue (see `application_controller.erl:387-390` and
`lib/kernel/doc/references/app.md:51-52`). Variant names
CamelCase the wire form regardless.

Long-tail / vendor keys not in the typed enum land in
`AppKeys::other` from `get_all_key`. *Engineering reason:*
their value shapes drift across OTP versions and tool
ecosystems; closed-typing them is premature without a consumer
profile that needs them strongly typed.

Note: `runtime_dependencies` is parsed by `systools` from the
`.app` source but is *not* stored in the application controller's
ETS state, so `get_all_key/1` will not return it. To inspect
that property, consume the `.app` resource via
`rizer-app-resource` instead.

### ApplicationKeyValue enum

```text
pub enum ApplicationKeyValue {
    String(String),                    // description / vsn / id
    AtomList(Vec<Atom>),               // modules / registered / *_applications
    IntegerOrInfinity(IntegerOrInfinity),  // maxP / maxT
    Env(Vec<(Atom, Term)>),
    Mod(Option<ModCallback>),          // {} -> None ; {M, Args} -> Some
    StartPhases(Option<Vec<StartPhase>>),  // undefined -> None
}

pub enum IntegerOrInfinity {
    Integer(i64),
    Infinity,
}

pub struct ModCallback {
    pub module: Atom,
    pub args: Vec<Term>,
}

pub struct StartPhase {
    pub phase: Atom,
    pub args: Vec<Term>,
}
```

`ModCallback` and `StartPhase` mirror `rizer-app-resource`'s
shapes (without the `Vsn` directive complexity, which is a
source-file concern). The duplicate type-shape is deliberate:
the live runtime carries simpler values (rebar3 has already
resolved any directives), so a thinner mirror keeps both crates
single-purpose.

### AppKeys struct

Result of `get_all_key/1`. Every well-known key surfaces as a
typed `Option`; the long tail goes into `other`.

```text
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
    /// Keys not in the typed set (vendor-specific, OTP-version
    /// drift, `runtime_dependencies`, etc.). Order preserved.
    pub other: Vec<(Atom, Term)>,
}
```

`mod_callback` and `start_phases` carry `Option<Option<...>>`:
the outer `Option` distinguishes "not present in the reply"
from the inner `Option`'s "present but degenerate" (`mod_callback`:
`{mod, []}` library-shape; `start_phases`: literal atom
`undefined`).

### Error type

Same taxonomy as `rizer-system-info`; only the
`ErrorKey::Application` variant is new.

```text
pub enum AppRuntimeLiveError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeKey {
        call: &'static str,
        key: ErrorKey,
        got: TermDescription,
    },
    RpcEncode(RpcEncodeError),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str },
}

pub enum ErrorKey {
    WhichApplications,
    GetAllEnv,
    GetAllKey(ApplicationKey),       // which spec-key decode failed
    GetAllKeyShape,                  // outer {ok, [...]} / undefined shape
    GetApplication,
    GetKey(ApplicationKey),
}
```

### Behavioural guarantees

1. **Stateless reads.** Every public method queries the
   application controller; none mutate remote state. There is no
   mutating counterpart to `system_flag` in this crate.
2. **Reentrant in sequence.** Multiple sequential calls on one
   connection are supported. No one-call-per-instance constraint.
3. **`undefined` is `None`, not an error.** The `application`
   BIFs use the literal atom `undefined` to mean "not loaded /
   not present / not in any application." Wrappers translate to
   `Ok(None)`; they do not surface `undefined` as a decode error.
4. **Single decode error does not invalidate the connection.**
   `DecodeKey` ends the call but leaves `AppRuntimeLive` usable.
   Errors at the dist layer (`Adapter`, `Connect`, `NodeDown`)
   *do* invalidate the connection.
5. **Unknown spec-keys are preserved.** `get_all_key`'s reply may
   include keys we do not type (vendor extensions, `api_funs`,
   `runtime_dependencies`). These flow into `AppKeys::other` so
   the source is faithfully preserved.
6. **`get_application(Pid)` only.** The BIF also accepts a module
   atom (returning `get_application_module`); the live wrapper
   restricts to pid for v0.1 -- the per-process consumer profile
   is the load-bearing one. *Engineering reason:* surfacing the
   module form requires extending the encoder with a single
   atom-vs-pid branch; lands when a consumer needs it.

## Out of scope

### Out of domain

- **Mutating application lifecycle.** `application:load/1,2`,
  `unload/1`, `start/1,2`, `stop/1`, `ensure_all_started/1,2,3`,
  `ensure_started/1,2`, `takeover/2`, `permit/2`,
  `set_env/1,2,3,4`, `unset_env/2,3` are out of scope. This is a
  *runtime-only-query* crate; mutating the application lifecycle
  belongs to a `rizer-app-control` sibling earned by a consumer
  profile (deploy automation, controlled restarts) that does not
  yet exist.
- **`get_supervisor/1`.** The supervisor-root pid lookup belongs
  next to `rizer-cluster::app::supervision_tree` -- it walks
  into supervision-tree introspection, which is owned there.
- **`info/0`.** Unspecified return type per the OTP spec
  (`-spec info() -> term()`); reserved for internal-tooling use.
  Out of domain until a consumer profile types its shape.
- **Salsa, async.** ADRs 0002 / 0003. Layer 5 (I/O-allowed,
  sync). An async wrapper lands as a sibling adapter when a
  consumer demands.
- **Logging.** Foundation rule: return data, don't log.
  Diagnostic info is in `AppRuntimeLiveError`.

### Deferred (with engineering reason)

- **`get_application(Module)` module form.** Same BIF accepts a
  module atom; the live wrapper restricts to pid for v0.1.
  *Engineering reason:* dispatches to
  `application_controller:get_application_module/1` rather than
  going through the group_leader chain. Pid form serves the
  load-bearing diagnostic consumer profile. Module form lands
  non-breakingly via a sibling method when a consumer surfaces.
- **`get_env(App, Key)` / `get_env(App, Key, Default)`.** Per-key
  env lookup. *Engineering reason:* a faithful typed shape for
  the value depends on per-key knowledge consumers do not yet
  push us toward; consumers fetch `get_all_env(App)` and walk the
  list. Lands non-breakingly when a consumer surfaces.
- **`which_applications(Timeout)` form.** The timeout-bounded
  variant. *Engineering reason:* the wrapper carries a
  per-call `DEFAULT_RPC_TIMEOUT` at the dist layer; the
  application-side timeout is the same idea applied earlier.
  Lands when a consumer's slow-application-controller workload
  surfaces the need.
- **`loaded_applications/0`.** Same shape as
  `which_applications/0` but lists loaded-but-not-started apps.
  *Engineering reason:* prior art in `rizer-cluster::app` covers
  it; lifting that variant in lock-step with
  `which_applications` lands non-breakingly when a consumer's
  pre-start diagnostic surfaces.
- **`ApplicationKey::Custom(Atom)` escape hatch.** Same shape as
  `rizer-system-info`'s deferred `Custom` variant. *Engineering
  reason:* vendor keys land in `AppKeys::other` from
  `get_all_key`; a `get_key(app, Custom("foo"))` shape adds
  non-breakingly when a consumer surfaces the workload.
- **`rizer-app-runtime-async`.** Async sibling adapter. ADR
  0002 deferral; lands when an async consumer demands.
- **Criterion benchmarks.** Per ADR 0015. The hot path is ETF
  decode; per-key decoding is shallow. *Trigger:* a consumer
  with a high-frequency snapshot workload (sub-second polling
  of `which_applications` plus `get_all_env` across many apps).
- **Per-call read-timeout knob.** v0.1 uses a fixed
  `DEFAULT_RPC_TIMEOUT` (5 seconds) matching the other
  phase-9.5 crates. *Engineering reason:* same tuning case as
  the others; lands when a consumer needs to deviate.

## Definition of done for v0.1

- `AppRuntimeLive::connect`, `which_applications`, `get_all_env`,
  `get_all_key`, `get_application`, `get_key`, `peer`, `close`
  implemented as documented.
- `Adapter` trait abstracting the dist control plane (mirrors
  `rizer-process-info::Adapter`); `DistConnection` impl ships;
  test-only mock recorded in `tests/`.
- `ApplicationKey` enum, `ApplicationKeyValue` enum,
  `IntegerOrInfinity` / `ModCallback` / `StartPhase` /
  `ApplicationEntry` / `AppKeys` defined per the shapes above.
- `AppRuntimeLiveError` / `ErrorKey` with the variants above;
  per-error-variant unit tests as in `rizer-process-info` /
  `rizer-system-info`.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map` with
  same edges as `rizer-system-info`.
- Unit tests:
  - Key -> wire-atom encoding for every `ApplicationKey` variant.
  - Encoder tests: each public method produces the expected
    `(module, function, args)` `RpcEnvelope`.
  - Per-key decoder tests for every `ApplicationKey`: happy
    path (typed value decodes) + one malformed input -> `DecodeKey`.
  - `which_applications` list parsing: charlist + binary
    description/vsn, mixed list, malformed entry.
  - `get_all_env` proplist parsing: env values are arbitrary
    `Term` (no per-value typing); reply shape must be a list of
    2-tuples or a `DecodeKey` surfaces.
  - `get_all_key` envelope parsing: `undefined` -> `None`;
    `{ok, [...]}` -> `Some(AppKeys)` with known keys typed and
    unknown keys in `other`.
  - `get_application` envelope parsing: `undefined` -> `None`;
    `{ok, Atom}` -> `Some(Atom)`; any other shape -> `UnexpectedReply`.
  - `get_key` envelope parsing: `undefined` -> `None`;
    `{ok, Value}` -> per-key decode of `Value`.
  - `mod_callback` parsing: `[]` -> `Some(None)`; `{M, [args]}` ->
    `Some(Some(ModCallback))`.
  - `start_phases` parsing: atom `undefined` -> `Some(None)`;
    list of pairs -> `Some(Some(Vec<StartPhase>))`.
  - `maxP` / `maxT` parsing: integer / atom `infinity`.
  - Reply unwrapping: every public method's reply variants
    surface correctly.
- Mock-adapter test: a sequence of
  `which_applications -> get_all_env -> get_all_key ->
   get_application -> get_key` against a recorded mock confirms
  RPC envelopes are sent in order with the right module/function
  pair each time.
- Integration test against the mise-pinned OTP 28 toolchain:
  spawn an Erlang node, connect, call:
  - `which_applications()` -> contains `kernel` and `stdlib`.
  - `get_all_env(kernel)` -> non-empty list.
  - `get_all_key(kernel)` -> `Some(keys)`, `keys.vsn` is `Some(s)`,
    `s` starts with a digit (semver-ish).
  - `get_all_key(no_such_app)` -> `Ok(None)`.
  - `get_key(kernel, Vsn)` -> `Some(String(_))`.
  - `get_key(kernel, Applications)` -> `Some(AtomList(_))` containing
    at least one entry.
  - `get_key(no_such_app, Vsn)` -> `Ok(None)`.
  - `get_application(<self pid>)` -> `Ok(None)` (the fixture
    erl is `-eval timer:sleep`, run from the shell process which
    is not in any application).
- No separate oracle file. Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle is owned by `rizer-etf`.
- All five gates green (build, test, clippy, fmt, check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated from
  `candidate` to `v0.1 ready`.

## Trust model

Same as `rizer-process-info` / `rizer-system-info`: the remote
node is one the user chose to connect to, authenticated via
cookie at the dist layer. Same-access caveat applies. No
mutating BIFs are exposed at v0.1; the crate is read-only.

## Performance budget

- Workload: low-frequency polling for deployment-state diffs
  (every N seconds, typical N=5..60). Per-call cost is
  dominated by the ETF decode of the reply (a few atoms /
  integers per app entry; `get_all_env` proplist size is
  workload-dependent).
- Budget: per-call wrapper overhead under 100 microseconds at
  typical reply sizes. Snapshot interval is workload-driven.
- Memory: O(reply size). `which_applications` reply scales with
  app count (~50-100 entries on a busy node); `get_all_env`
  scales with the env proplist (typically a few dozen entries
  per app).
- "Don't be embarrassing": `which_applications()` plus
  `get_all_env(App)` per app once per minute on a 50-app node
  delivers without the wrapper becoming the bottleneck.
- Benchmarks: deferred per ADR 0015.

## Test strategy

- **Unit tests** for key->atom encoding, per-key decoders
  (happy + malformed), reply unwrapping, and per-error-variant
  coverage.
- **Mock-adapter test** confirms call sequencing across all five
  BIF families on one connection.
- **Real-fixture integration test** against the mise-pinned
  OTP 28: connect, exercise every public method with at least
  one representative argument plus a "missing application" /
  "missing key" negative case. Per ADR 0016, no separate
  oracle file.
- **No fuzz target.** Wire-format fuzzing is owned by
  `rizer-etf`; per-key decoders are mechanical extracts from
  typed sub-shapes.
- **No proptest at v0.1.** Key set is small enough to enumerate;
  per-byte property tests live in upstream parsers.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`, `rizer-erldist-blocking`, and `thiserror`. No
tokio, no async-std, no salsa, no logging. `Send` (the
underlying adapters are `Send`); not `Sync` (one consumer per
connection).

## Open questions

1. **Cluster consolidation after this crate lands.** Per the
   process-info / system-info open-question 1 thread (revised
   2026-05-10): defer the cluster::process / cluster::system /
   cluster::app delegation refactor until this crate ships,
   then consolidate all three pairs (cluster::{process,
   system, app} delegating to the live-wrapper crates) in one
   focused refactor with a single canonical-shape decision.
   `rizer-explorer` is on the migration path. Layer rule
   already permits the moves (cluster is layer 6, this crate
   is layer 5). The shape divergence to reconcile: cluster
   uses sans-io triples for which_applications;
   loaded_applications / supervision_tree / application_master
   are owned by cluster only at this point and must remain
   there or get split (supervision_tree is supervisor-module,
   not application-module; out of scope for this crate).
2. **`Custom(Atom)` escape hatch.** See *Deferred*. Worth
   surfacing for v0.2? Trigger: a tool builder surfaces a
   vendor key they want to fetch via `get_key` rather than
   pulling the whole `get_all_key` and walking `other`.
3. **`get_application(Module)` module form.** See *Deferred*.
   Trigger: a static-analysis consumer wants to map a module
   reference to its owning application at runtime (e.g. for an
   xref bridge that resolves to-app at runtime).

## Notes on design choices

- **Connection-owning, not borrowing.** Same reasoning as the
  prior phase-9.5 crates. v0.1 keeps the connection-owning
  shape for symmetry; a shared-connection abstraction earns
  its place when a consumer surfaces multi-wrapper composition.
- **Closed `ApplicationKey` enum at v0.1.** Thirteen typed
  variants cover the OTP `.app` resource catalogue. Vendor /
  long-tail keys land in `AppKeys::other` from `get_all_key`
  so the source is preserved without forcing closed-typing
  premature shapes. Adding variants in later versions is
  acceptable churn.
- **`ApplicationKeyValue` is a union.** Each key returns one of
  a small set of shapes (string, atom-list, integer-or-
  infinity, env-proplist, mod-callback, start-phases). A
  typed-key-yields-typed-value pairing is the natural shape;
  consumers pattern-match on the value enum arm matching their
  key.
- **`get_all_env` returns `Vec<(Atom, Term)>`, not a typed
  union.** Application environment values are arbitrary
  user-defined terms (config booleans, port numbers, tuple
  shapes, lists of records). Typing them at the BIF wrapper
  level would force every consumer through the same lattice;
  passing through `Term` lets each consumer decode the
  shape it knows.
- **`get_application(Pid)` only.** Module form is deferred.
  The pid form is the load-bearing consumer profile -- "this
  pid is misbehaving, which application owns it?" The module
  form serves a different use case (static-analysis ->
  runtime mapping) that is not yet in play.
- **`IntegerOrInfinity` as a typed sum.** The OTP `.app` spec
  permits `maxP` / `maxT` to carry the literal atom
  `infinity` in addition to a positive integer. Surfacing this
  as `Option<i64>` would conflate "absent" with "infinity";
  the typed sum keeps the distinction.
- **`mod_callback: Option<Option<ModCallback>>`.** The outer
  `Option` says "was the key in the reply at all?" (relevant
  for `AppKeys` from `get_all_key`). The inner `Option`
  distinguishes a library application (`{mod, []}` -> `None`)
  from an active application (`{mod, {M, Args}}` ->
  `Some(ModCallback)`). The double-option is unavoidable given
  the spec's two layers of "not present"; `get_key(app, Mod)`
  drops the outer layer (returns `Option<ApplicationKeyValue>`
  whose `Mod` arm carries the inner `Option<ModCallback>`).
- **`Layer 5` not `Layer 6`.** Same reasoning as
  `rizer-process-info` / `rizer-system-info`: this crate owns
  a `DistConnection` directly and is adapter-flavoured.
  Layer 6 (`rizer-cluster`) is the analysis-and-toolkit tier
  that *consumes* adapters.
