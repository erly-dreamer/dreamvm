# Resilience

How erly's crates behave when things go wrong: a malformed
BEAM, a missing chunk, a partial dist message, a peer that
disconnects mid-handshake, a corrupt fixture. Resilience here
is about graceful behaviour under those conditions, not about
hardening against an attacker; that distinction is in
`trust-model.md`.

The user-facing promise: foundation crates surface errors as
values, not panics. State machines stay in a defined state
across malformed inputs. Application crates that consume our
crates can build resilient tools without re-inventing the
boundaries.

## What resilience means here

- **Errors are values.** Format and protocol crates return
  `Result<T, E>` with typed error variants; they do not
  `panic!` on user input. `panic!` is reserved for invariant
  violations -- "this state cannot exist by construction" --
  not for user-facing input errors.

### Pool tier and tracing

Foundation, protocol, and capability codec crates do not log
 --  they return data and typed errors. The pool tier (layer 6+)
and node tier (layer 7+) may emit structured logs via
`tracing` for lifecycle events, peer state transitions, and
panic-recovery scenarios. Host crates inherit their Node's
posture.

The tokio pool adopts `tracing` from the start. The blocking
pool may opt in if a consumer surfaces a debuggability need.

`tokio-console` integration is behind a Cargo feature flag
on the tokio pool and node crates; opt-in only.

### Cancellation safety (async)

Every async public API in the workspace is **state-safe**
across cancellation: dropping the future at any await point
leaves the pool, RPC, and adapter state consistent. No leaked
pendings, no stuck wakers.

State-safe is NOT the same as **promptly cancellable**.
Dropping a future returned by `with_peer` does NOT stop a
closure already running on the worker task; the closure
finishes its current operation (or hits its codec timeout)
before the cancellation is observed. Consumers needing
prompt cancellation use explicit cancellation calls or
shorter codec timeouts.

Tests for each async public method must include a
cancellation-state-safety test: drop the future at each
await point, verify the post-drop pool / RPC state is
consistent. See ADR 0030 + master concurrency-direction
doc for the mechanism.
- **State machines stay in a defined state.** A protocol
  state machine that receives a malformed frame surfaces a
  decode error and remains in a defined state; the caller
  decides whether to disconnect, retry, or close. The state
  machine itself does not enter "broken" without saying so.
- **Defensive parsing at format boundaries.** IFF, ETF, dist
  framing, EPMD framing all reject malformed input with a
  structured error. Crashing on bad input is a bug, not an
  acceptable outcome.
- **Hard caps as correctness bounds.** Format-crate caps
  (term arity, literal size, bigint limbs, binary size) exist
  so the parser can stop cleanly when something upstream has
  gone wrong. Hitting them in normal use is itself a signal
  that something is off. They are not security limits and not
  performance targets.
- **Owned output depth uses heap worklists.** Encoding or otherwise
  traversing an already-owned recursive value must not consume the
  native call stack in proportion to its nesting depth. Use explicit
  worklists and preserve the format's observable visit order. This is
  separate from input resource policies: parsers still enforce their
  documented size, count, and allocation bounds before constructing values.
- **Input depth uses heap worklists too -- never a depth cap.**
  Nesting depth is not a resource to bound. OTP's decoders are
  iterative and impose no depth limit: the BEAM's `dec_term`
  (`erts/emulator/beam/external.c`) walks heap `WSTACK` / `ESTACK`
  stacks, and `erl_parse` is a yecc LALR parser whose stack lives on
  the process heap. A fixed nesting limit therefore rejects input OTP
  produces and accepts -- it trades a parity bug for a resilience one.
  If recursive descent would put the *input's* nesting on the native
  call stack, restructure the parser around explicit frames rather
  than capping it. `erly-etf` does this in both directions and is the
  pattern to copy: `decode.rs` decodes a term without putting compound
  children on the Rust stack, and `Term`'s `Drop` drains through a
  frame stack. Bound the input by size, count, and allocation, per the
  bullet above. "N levels covers any realistic term" is not a
  justification; it is the same "this cannot actually happen" argument
  the fabrication rules reject, and it has produced four divergences
  in this workspace already.

  The exception is a depth that OTP itself exposes as a *parameter* --
  `io_lib:format`'s `~P` and `~W` take a caller-supplied depth and
  truncate to `...`. Mirroring that is parity. Hardcoding a truncation
  depth into a renderer whose counterpart is `~p` is not.

  **The conversion is not free, and the cost is worth knowing.** Measured
  on `erly-erl-term`'s parser against a 3-5% run-to-run noise floor:
  realistic file input (a real `kernel.app.src`, an `.appup`, a
  depth-4 `sys.config`) is *indistinguishable* -- deltas inside the
  floor with an unstable sign. Structure-dense input -- many small
  compounds, minimal token payload, maximal frame churn per byte -- is
  consistently **~5% slower** with frames. The cost is inherent: per
  child, a `Vec::last_mut` bounds check plus a frame-tag match plus an
  index write-back, against a loop index living in a register. No tweak
  recovers it. Pay it: the alternative is a parser that aborts the
  process on attacker-chosen input, and ~5% on an input shape that is
  not the common case is a good trade for that.
- **Foundation crates do not log.** They return data and
  errors. Logging is an application-layer concern. A
  foundation crate that does its own logging makes downstream
  log routing harder.

## Fail-fast for invariant violations

The line: degrade gracefully on user-facing conditions
(parsing, input shape, decoder errors, malformed peer
messages). Fail fast on framework-level invariant violations
(layer-rule violations, identity-type misuse that cannot occur
by construction, positional side-table mis-alignment, missing
registry entries).

Specific decisions:

- **`unwrap` after a length guard:** acceptable. The check is
  the contract; the panic message reads the contract back.
- **`unwrap` on a value our own constructor produced:**
  acceptable. We trust ourselves.
- **`expect` on environment-level invariants** (e.g. a
  fixture file the build script generated): acceptable. The
  failure mode is "the build is broken," not a runtime
  condition.
- **`unwrap` on user-supplied input:** never. Errors are
  values at format boundaries.

## What resilience is not

- **Not adversarial-input hardening.** Findings framed as
  "attacker can crash the parser" are usually misframed under
  the trusted-input model. See `trust-model.md`.
- **Not retry-at-any-cost.** A failed decode reports the
  failure; the caller's lifecycle is the recovery path.
  Foundation crates do not retry on their own.
- **Not perfectionism.** A protocol crate that surfaces a
  decode error and remains in a defined state has done its
  job; we do not invent placeholder state to "keep going" past
  a malformed message.
- **Not defence against impossible states.** Adding a
  defensive branch for a condition the surrounding invariants
  rule out is accidental complexity, not resilience. The bar
  for "cannot occur" is reading the surrounding code with
  confidence in the invariant, not exhaustive proof.

## Patterns to maintain

Worth holding the line on as the project evolves:

- Typed error enums per crate, with the crate's name in the
  type (`BeamParseError`, `EtfDecodeError`, `DistError`,
  `EpmdError`, `SpawnNotNegotiated`, `ZeroCreation`). Variants
  describe the failure shape; downstreams pattern-match.
- **Closed adapter vs open extension trait.** Most erly
  crates are closed adapters that wrap a specific pipeline
  (one decode path, one protocol, one backend); their error
  type carries concrete typed source fields per variant
  (`source: EtfDecodeError`, `source: io::Error`). A few
  crates expose an extension trait designed for third-party
  implementations (`erly-cluster-strategy`'s
  `DiscoveryStrategy` is the current example). Their error
  type takes a `Box<dyn std::error::Error + Send + Sync +
  'static>` for the source slot so a third-party impl can
  preserve its own typed error end-to-end; in-tree consumers
  downcast through `Error::source()`. The rule: closed
  adapter -> per-variant typed source. Open extension trait
  -> boxed source. Mixing the two in one crate is the wrong
  trade.
- **Never coerce a typed error into a string-stuffed
  `io::Error`.** `io::Error::other(e.to_string())` and
  `io::Error::new(kind, e.to_string())` flatten the typed
  source into bytes; consumers cannot downcast, the source
  chain breaks. If a wrapping error variant cannot hold the
  typed inner, the wrapping type is the wrong shape -- widen
  it (`Box<dyn Error>` for open-trait crates, a new variant
  for closed adapters) rather than collapse the typed
  identity. Synthesising a fresh `io::Error` from a static
  string for an unreachable fallback is fine; stringifying a
  real typed error to fit a too-narrow slot is the antipattern.
- State machines expose their state as a typed enum;
  inspecting the current state is a public surface, not an
  internal detail. Adapters need it for observability.
- Hard caps surface as a typed error variant, not as silent
  truncation.
- No logging in foundation or protocol crates. Trace events
  through observability hooks at the application layer if
  needed; do not bake `log` or `tracing` calls into the
  decoder.

## Implications for triage

- A real things-go-wrong path producing an ungraceful failure
  (panic on user input, wedge in a state machine, silently
  swallowed decode error, deadlock in an adapter, broken-pipe
  wedge) is in scope and earns priority.
- Inconsistency between resilience patterns (one decoder
  returns `Result`, another panics on the same shape of
  input) is itself a resilience bug.
- Defensive layers for conditions that cannot occur given
  surrounding invariants are out of scope.
- Aborting on conditions where graceful degradation is right
  ("this should panic on a malformed peer message") is the
  wrong direction; the established pattern is reject-and-
  report-as-typed-error.
