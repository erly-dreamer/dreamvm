# Resilience

How DREAM's runtime behaves when things go wrong. Errors-as-values
at boundaries; fail-fast on invariant violations; the interpreter
stays in defined states across all valid bytecode.

This is the things-go-wrong axis, not the adversary axis. See
`trust-model.md` for the adversary axis.

## Errors at format boundaries

`dreamvm-loader` and the erly format crates it consumes treat
malformed inputs as data, not as exceptional control flow. Decode
errors surface as typed errors carrying enough diagnostic detail
to identify what went wrong:

- The chunk or term that failed to parse.
- The byte offset (when applicable).
- The expected shape vs the observed shape.

A malformed `.beam` file produces `Err(LoadError::...)`, not a
panic. The caller decides whether to abort, log, or surface the
error to the user.

## Errors at the BEAM-Rust boundary

Where DREAM crosses between Rust code and Erlang-level execution
(BIFs, the interpreter, error-model unwinding), errors take both
shapes simultaneously:

- **Rust side**: `Result<T, E>` with a typed error enum.
- **BEAM side**: an Erlang exception (`{badarg, ...}`, `{badmap,
  ...}`, etc.) with the canonical shape OTP defines.

A BIF that returns `Err(BifError::BadArg)` from Rust converts to
`{error, badarg}` on the Erlang side before the interpreter
observes it. The two shapes are isomorphic and the conversion
points are explicit, not implicit.

## State machines stay in defined states

The interpreter is a state machine. Across all valid bytecode (any
`.beam` the loader accepts), the interpreter:

- Never reaches `unreachable!()` in release builds.
- Never panics on a malformed instruction stream.
- Never corrupts a process's heap.
- Never violates reduction accounting in a way that starves other
  processes.

These are non-negotiable invariants. Violations are bugs, not
hardening opportunities.

## Hard caps as correctness bounds

Per-process and per-VM hard caps exist to give the runtime a clean
failure mode under pathological inputs, not as security limits and
not as performance targets:

- Max heap size per process: terminates the process with a
  `system_limit` exit reason, matching OTP.
- Max message queue length: terminates the process under the same
  rule.
- Max atom table size: matches the OTP default (and is configurable
  per the atom-table design).

These caps exist so that pathological behaviour terminates the
offending unit (process, module load) cleanly rather than
destabilizing the VM. They are not the multi-tenant resource
limits; that work is v0.5+.

## Fail-fast at framework invariants

Some invariants cannot be violated by valid bytecode and only fire
when DREAM's own code violates an internal contract:

- A layer-rule violation (a layer-N crate calling layer-N+1).
  Caught by `cargo xtask check-layers` at CI; a runtime
  manifestation indicates a missing dep declaration.
- An identity-type misuse that the type system cannot rule out.
  (E.g., constructing an `AtomIndex` outside the
  `dreamvm-atom-table` crate; the constructor is private.)
- A `Repr` variant whose discriminant got corrupted (e.g., by a
  GC bug). Falls into the same "DREAM bug" category as a heap
  corruption.

These are panic-worthy. The runtime's job is to surface them loud
and fast so a debug build catches them under test, not to mask them
with a fallback path.

## Degrade gracefully on user-facing input

DREAM is user-facing infrastructure. A crashing VM is worse than a
typed error reported to the user. So:

- The CLI surfaces structured errors with actionable messages,
  not stack traces.
- The library API returns `Result<T, E>` for any operation that
  can fail on user input.
- The interpreter converts Rust panics inside BIFs into Erlang-
  level exceptions (`{error, {panic, ...}}` matching OTP's NIF
  panic-isolation discipline).

## `unwrap` discipline

- `unwrap` after a length / shape guard the type system can't
  express is fine; the guard documents the invariant.
- `unwrap` on user-supplied input (loaded bytecode, CLI args,
  config files) is never fine -- use `Result` with a structured
  error.
- `unwrap` in tests is fine; tests are not user-facing.
- `unwrap` in `xtask` build-time code is fine; xtask is dev-
  tooling.

## No logging from foundation crates

Foundation crates (`dreamvm-term`, the erly format crates) return
data and errors. They do not log. Logging is a higher-tier concern
that lives in the application crates (`dreamvm`, `dreamvm-cli`)
and the v0.5+ observability crates (`dreamvm-logging`,
`dreamvm-observability`).

This keeps the foundation layer composable: a test driver, a
library consumer, and the CLI binary all decide how to surface
errors; none of them inherit logging machinery they didn't ask
for.

## Crashing a process vs crashing the VM

A crashing **process** is normal BEAM behaviour: `error`, `exit`,
or `throw` propagates through links and monitors. DREAM matches
this exactly.

A crashing **VM** is a DREAM bug. The interpreter has no business
panicking on valid bytecode. If it does, that is a P1 fix that
ships before the next release.
