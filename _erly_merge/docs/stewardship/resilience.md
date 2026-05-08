# Resilience

How rizer's crates behave when things go wrong: a malformed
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
  `EpmdError`, `RpcEncodeError`). Variants describe the
  failure shape; downstreams pattern-match.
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
