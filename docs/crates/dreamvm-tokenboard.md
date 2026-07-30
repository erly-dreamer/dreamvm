# dreamvm-tokenboard

`dreamvm-tokenboard` contains the Rust half of the Tokenboard acceptance
application. It gives the whole-system tests a realistic native component to
assemble with Phoenix and exercise through public DREAM interfaces.

Layer: 10, modelled as an external application beside `dreamvm-native`

## Scope

The crate owns the fixture's:

- native implementation of the `ExTokenize` NIF-shaped API;
- Rust services started from an Elixir supervision tree;
- ordinary gen-server calls, timers, cancellation, and resource behavior used
  by the Tokenboard scenarios;
- typed calls from Rust into the fixture's Elixir policy module; and
- rule-1.2 and rule-1.3 build variants used to prove process-level native
  rollout behavior.

These implementations should cross the same public SDK, OTP, and assembly
boundaries available to an application. Test-only shortcuts into runtime
internals would weaken the acceptance evidence.

The pool manager and document watcher register through the public
`dreamvm-native` child macros. The acceptance UI proves supervision by
observing replacement pids and fresh service state rather than keeping
VM-persistent application counters. The document watcher also uses the public
fiber call API for its typed request to the ordinary Elixir config server.

A second Tokenboard application instance inside one VM is not a supported
ownership unit because both services intentionally use fixed registered names.

## Boundaries

This is an acceptance fixture, not a general-purpose tokenizer or a second
Rust SDK. Reusable interop APIs belong in `dreamvm-native`,
`dreamvm-host-runtime`, or the relevant runtime crate. Phoenix application code
and user-visible assertions belong under `acceptance/` and
`dreamvm-acceptance`.

The rule-1.3 feature produces a separately linked executable. It does not imply
dynamic Rust code loading: native updates replace an operating-system process,
as described by ADR 0032.

`ExTokenize.score/1` keeps its policy calls inline on the caller's process.
Because that process environment cannot cross to a dirty worker, the native
loop accepts at most 16 KiB and 128 tokens per call, and raises `system_limit`
before invoking policy when either bound is exceeded.

## Validation

Unit tests cover the native rule and service behavior. The Tokenboard
tokenizer tests also require each returned token to own only its exact final
byte capacity, preventing per-token geometric buffer growth.
`term_frequency/1` scans borrowed token slices, retains one owned buffer per
distinct case-folded map key, and reuses one fold scratch buffer. Its allocation
regression requires a repetitive document to use the same allocation count as a
short document with the same vocabulary. Acceptance tests provide the
load-bearing evidence by assembling the crate into an application executable
and driving it through HTTPS, LiveView, OTP calls, supervision, and
distribution.
