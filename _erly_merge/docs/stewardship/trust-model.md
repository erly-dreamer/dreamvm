# Trust model

What rizer's crates protect, what they do not protect against,
and how those choices shape design and triage.

The trust model is per-crate-tier because the input shape and
the threat surface differ. The shapes below are the broad ones;
each crate's scope doc may narrow them further but does not
broaden them without an ADR.

## Format crates

`rizer-beam-format`, `rizer-etf`, source-format crates: trust
user-supplied bytes from the user's own toolchain.

In scope:

- **Caps that fail clean on corrupt or wrong-version input.**
  `MAX_TERM_ARITY`, `MAX_LITT_SIZE`, `MAX_BIGINT_LIMBS`,
  `MAX_BINARY_TERM_SIZE`, the LARGE_TUPLE / LIST / MAP allocation
  guards. The failure mode without these is "the parser
  exhausts memory on a corrupt BEAM," not "an attacker
  controls the BEAM." The cap exists so the parser can stop
  with a clear error rather than OOM.
- **Defensive parsing at format boundaries.** IFF, ETF, source
  decoders all assume their input could be wrong. Rejection
  with a structured error is the right outcome; crashing is
  not. See `resilience.md`.
- **Rejecting malformed input cleanly.** Surfaced as typed
  errors, not panics.

Out of scope:

- **DoS hardening against adversarial machine-generated BEAMs.**
  Caps tuned to defeat an attacker constructing inputs are not
  the bar. We fix wrong-answer bugs that surface on extreme
  inputs but we do not architect around the attacker case.
- **Rejecting "weird" but well-formed BEAM constructs.** If
  Erlang / Elixir / Gleam produced it via a real toolchain, we
  parse it.
- **Cryptographic verification of input.** BEAMs carry no
  signature; we do not invent one.

## Protocol crates

`rizer-cookie`, `rizer-epmd`, `rizer-erldist`, `rizer-rpc`, and
future protocol-tier crates: trust authenticated peers
(cookie-based, where applicable) for the protocol's claims about
identity and framing. Do not trust message contents to be well-
formed.

In scope:

- **Decoder-side validation.** Frame headers, length prefixes,
  tag tables. Malformed inputs surface as typed errors; the
  caller decides whether to disconnect, log, or recover.
- **Cookie-based authentication semantics where the protocol
  defines them.** `rizer-cookie` is the home for the cookie
  primitive itself; protocol crates use it in the standard
  shape OTP defines. We do not invent a parallel auth scheme.
- **State-machine correctness under accidentally-malformed
  inputs.** A misconfigured peer or a BEAM-version mismatch
  produces a structured error, not a wedge or a panic.

Out of scope:

- **Defending against adversarial peers past the cookie.**
  EPMD-based dist is plaintext and cookie-authenticated; that
  is the OTP threat model, and we match it. Hardening against
  an authenticated-but-malicious peer is OTP's territory.
- **Wire-level confidentiality / integrity.** TLS dist is a
  separate adapter; the foundation crates are plaintext
  state machines.

## Adapter crates

`rizer-erldist-blocking` and similar runtime adapters: inherit
the underlying protocol crate's trust model and add their own
runtime concerns (timeouts, deadline wheels, connection
lifecycle). Adversarial-peer caveats from above stay out of
scope.

## Analysis crates

Trust their inputs (IR produced by upstream foundation crates).
Validation is at the format-crate boundary; by the time IR
reaches an analysis pass, the bytes have been validated.

A finding framed as "an adversarial IR shape can crash the
analysis layer" is misframed: IR shapes are produced by our
own lifters from validated bytes. Bugs in the analysis layer
are correctness bugs, not security bugs.

## Application crates

Make their own trust decisions per the deployment shape. An
LSP server consuming editor input has different concerns than
a CLI consuming a single file, and a long-running Rust-side
service participating as a BEAM cluster peer has a different
posture again (continuous uptime, peer churn handled gracefully,
operator-grade observability) than an ephemeral analysis tool
(run-to-completion, single-shot input, exit on first error).
Foundation and protocol crates serve both shapes; the
application-level trust decisions live in the application or
service's own scope doc.

## Host crates

Host crates (`rizer-X-host-{blocking,tokio}`) trust validated
inputs from their `rizer-node-{blocking,tokio}` instance plus
the configured peer trust level. Local process registration /
supervision / mailbox routing are consumer-supplied
configurations, not network inputs. The host crate's API
surface treats consumer-supplied data the same way the rest
of the application tier does.

## Same-access caveat

Same-access scenarios are out of scope across the board. A
user running rizer-based tools against their own filesystem,
their own cluster, or their own BEAMs is operating with their
own access; we do not protect them from themselves.

## Direction under consideration

If rizer-based tools are ever embedded in a shared service or
a CI sandbox consuming BEAMs from less-trusted sources, the
threat model changes. Tighter caps, message size limits,
sandbox-friendly resource bounds, and capability-style
restrictions become relevant. See
`roadmap/shared-service-mode.md`.

## Implications for triage

- A finding framed as "defend against malicious BEAM bytes" is
  misframed under the format-crate model; decline. Reference
  this doc.
- A finding framed as "the parser OOMs on a corrupt BEAM" is
  in scope; bound the cap and fail clean. Same applies to
  any decoder walking attacker-controlled tree shapes.
- A finding framed as "an authenticated dist peer can cause
  X" is misframed under the protocol-crate model unless X is
  a wedge or panic; cookie-authenticated peers are trusted.
- Information disclosure findings (panic locations, version
  strings) framed against a host-compromise threat model are
  misframed. Revisit if the shared-service direction is taken
  up.
