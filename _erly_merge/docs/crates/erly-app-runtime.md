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

The sans-io codec for the runtime-only-query surface of the OTP
`application` module:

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

This crate owns the wire encoders, the reply decoders, the
typed reply shapes, the typed key enum, and the codec error
type. Pure functions over `erly_etf::Term`; no I/O, no
connection management, no `Adapter`.

Two consumer profiles compose against this surface:

- **Live**: `erly-app-runtime-blocking::AppRuntimeClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives
  the RPC round trip, and feeds the reply through these
  decoders. Tool builders that want a synchronous client use
  that crate.
- **Sans-io**: `erly-cluster::app` calls these encoders + a
  `ReplyParser` wrapped around these decoders to build its own
  `(PendingId, DistMessage, ReplyParser<T>)` triple, letting the
  consumer drive the round trip. Tool builders that need to
  multiplex RPC with trace events use that path.

ADR 0017 split this crate from a previously-conflated shape
(codec + live client in one layer-5 crate) so the sans-io
property of consumers like `erly-cluster` is preserved by
construction at the dep-graph level.

References:

- `~/github/erlang/otp/lib/kernel/src/application.erl`:
  - `which_applications/0` spec lines 710-727
  - `loaded_applications/0` spec lines 746-749
  - `get_all_env/1` spec lines 948-953
  - `get_all_key/1` spec lines 996-1002
  - `get_application/1` spec and clauses lines 1017-1029
  - `get_key/2` spec lines 972-980
- `~/github/erlang/otp/lib/kernel/src/application_controller.erl`:
  - `maxP`/`maxT` wire-atom shape lines 387-390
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
```

The same `parse_which_applications_reply` decoder serves
`loaded_applications/0` -- the wire shape is identical (per
the OTP spec). Encoder coverage is full and per-BIF.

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

The live wrapping (`erly-app-runtime-blocking::AppRuntimeClientError`)
re-surfaces these three variants verbatim and adds four live-only
variants (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`).
`From<AppRuntimeError> for AppRuntimeClientError` lets live
methods `?`-propagate.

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

## Out of scope

### Out of domain

- **Live drive loop.** `AppRuntimeClient`, `connect`, `peer`,
  `close`, and the four live-only error variants live in
  `erly-app-runtime-blocking`. ADR 0017 split that surface out so
  the sans-io property is preserved by construction.
- **Mutating application lifecycle.** `application:load/1,2`,
  `unload/1`, `start/1,2`, `stop/1`, `ensure_all_started/1,2,3`,
  `ensure_started/1,2`, `takeover/2`, `permit/2`,
  `set_env/1,2,3,4`, `unset_env/2,3` are not implemented. These
  are in-domain: same module, same RPC codec shape (encode args,
  send RPC, parse reply), and the `erly-supervisor` precedent
  ships `start_child` / `terminate_child` / `delete_child` in its
  codec. A tool builder using `erly-app-runtime-blocking` to
  query applications on a remote peer would expect to also
  `start` / `stop` them via the same client. The former scope-doc
  language routed these to `erly-app-control`, but that crate is
  a Layer 8 local-host (application controller on a
  `NodeSubstrate`), not a remote-RPC codec; it does not cover
  this use case. **No engineering blocker; implementation gap.
  The `Status: ready` claim is in tension with this gap.**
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

## Definition of done for v0.1

- All six encoders return correctly-shaped `RpcEnvelope`s per
  the OTP source citations above.
- All five decoders implemented; per-key value decoders cover
  every `ApplicationKey` variant.
- `parse_*_reply` unit tests cover happy + malformed paths per
  decoder (`tests/decoding.rs`).
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Differential oracle (ADR 0008 + ADR 0017): committed. 14 scenarios
  covering all distinct decoder branches
  (`which_applications`, `loaded_applications`,
  `get_all_env` known/unknown, `get_all_key` known/unknown,
  `get_application` module-form, `get_key` per
  String/AtomList/Env/Mod branches, `get_key` undefined-app).
  Generated by `cargo xtask gen-app-runtime-oracle`;
  committed at `crates/erly-app-runtime/tests/fixtures/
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
  work each; live consumers serialize many calls per session
  but the BIF round-trip dominates total cost.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger
  is a workload that issues thousands of application-runtime
  queries per second.

## Test strategy

- **Unit tests of decoders** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `AppRuntimeClient`.
- **Unit tests of encoders** (`tests/encoding.rs`): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly. Sans-io.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`,
  8 tests): generative structural and reply-side assertions.
  Encoder structural: `which_applications` (no-arg mf check),
  `which_applications_with_timeout` (full u32 Millis range,
  Integer/BigInt encoding paths), `get_all_env` (arbitrary app
  atom), `get_key` (all 13 ApplicationKey variants x arbitrary
  app atom), and `get_application` Pid-branch. Decoder
  round-trips: `parse_which_applications_reply`
  (Vec<ApplicationEntry> with arbitrary names/descriptions/
  versions via binary encoding), `parse_get_all_env_reply`
  (Vec<(Atom, Term)> proplist), `parse_get_application_reply`
  (Some(Atom) and None / undefined paths).
- **Inline decoder tests** (`src/decoding.rs`, 13 tests): per-`parse_*_reply`
  function unit cases, including the `None`-from-`undefined` return path
  and the `Option<Option<T>>` shape for `mod_callback` / `start_phases`.
  These are the most specific coverage for boundary cases that the oracle
  fixtures exercise only end-to-end.
- **Inline error tests** (`src/error.rs`, 7 tests): per-`AppRuntimeError`
  variant construction and `Display` / `From` impl coverage.
- **Inline type tests** (`src/types.rs`, 4 tests): `ApplicationKey` variant
  accessor correctness; `AppKeys` field-presence round-trips.
- **Live-driven invariants** (in `erly-app-runtime-blocking::
  tests::lifecycle` / `reply_unwrapping`): mock-adapter tests
  cover lifecycle invariants (reentrant in sequence, no extra
  envelopes on drop) and reply-shape envelopes (`undefined`
  vs `{ok, _}`) for each BIF. These belong with the live
  client; the codec tests here are pure-function unit tests.
- **Real-OTP integration** (in `erly-app-runtime-blocking::tests::
  realotp`): end-to-end against an `OtpFixture` ephemeral
  node. The `-blocking` crate inherits oracle discipline per
  ADR 0016 (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`,
  `tests/fixtures/app_runtime_oracle.toml`): 14 scenarios
  generated by `cargo xtask gen-app-runtime-oracle` against
  OTP 29.0.1. The probe loads a synthetic `oracle_app` with
  controlled catalogue values and calls each BIF family member
  via `rpc:call`; the Rust test decodes the captured hex bytes
  and asserts typed results against known inputs. Covers all
  distinct decoder branches: `Vec<ApplicationEntry>` wire shape
  (which/loaded applications); empty-vs-populated proplist
  (`get_all_env`); `Some(AppKeys)` vs `None` (`get_all_key`);
  module-to-application lookup (`get_application`); per-key
  `ApplicationKeyValue` variants (String, AtomList, Env, Mod);
  and `undefined`-app `None` return from `get_key`.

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
  without forcing the consumer through an escape hatch.
- **`Option<Option<T>>` for `mod_callback` / `start_phases`.**
  The outer `Option` is "not present in the reply"; the inner
  `Option` is "present but degenerate." Two distinct
  observable states; flattening them would lose information
  the OTP wire carries.
- **Re-export sans-io types from `-live`.** Live-client
  consumers do not need a direct dep on this crate just to
  name `ApplicationEntry` etc. -- the `-live` sibling
  re-exports per ADR 0017's API-stability commitment.
