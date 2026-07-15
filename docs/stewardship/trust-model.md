# Trust model

What DREAM's crates protect, what they do not protect against, and
how those choices shape design and triage.

The trust model is per-tier. DREAM targets the single-tenant
deployment shape: a user running their own bytecode on their own
machine (or as part of a trusted cluster).

## Format and loader crates

`dreamvm-loader` and the erly format crates it consumes
(`erly-beam-format`, `erly-beam-disasm`, `erly-etf`): trust user-
supplied bytes from the user's own toolchain.

In scope:

- **Caps that fail clean on corrupt or wrong-version input.**
  Inherited from the erly format crates -- they enforce the term-
  arity, literal-table, big-int, and binary-term-size caps and
  surface typed errors.
- **Defensive parsing at the format boundary.** Malformed `.beam`
  files are rejected with a structured error; the loader does not
  panic on bad input.
- **Rejecting unsupported chunks.** Older / newer OTP `.beam`
  chunks DREAM does not handle surface as a typed error naming
  the chunk; the loader does not "best-effort" load partial
  modules.

Out of scope:

- **Adversarial-bytecode hardening.** Caps tuned to defeat an
  attacker constructing malicious `.beam` files are not in scope.
  DREAM trusts bytecode that passed the loader's validation.
- **Cryptographic verification of `.beam` files.** BEAM files
  carry no signature; DREAM does not invent one.

## Runtime crates

`dreamvm-term`, `dreamvm-atom-table`, `dreamvm-error`, `dreamvm-
ir`, `dreamvm-interp`, `dreamvm-bif-erlang`, `dreamvm`: trust
loaded bytecode that passed the loader's validation.

In scope:

- **The interpreter stays in defined states across all valid
  bytecode.** A `.beam` that the loader accepts cannot crash the
  interpreter into UB; the worst case is an Erlang-level exception
  the calling process catches or terminates on.
- **Process isolation.** A crashing process does not corrupt
  another process's heap, mailbox, or scheduler state. Same
  guarantee as C BEAM.
- **Reduction-based fairness.** Long-running operations yield
  cooperatively at reduction boundaries. The interpreter does not
  starve other processes on a single long-running expression.

Out of scope:

- **Host-resource quotas per process.** Rust-owned memory caps, native
  scheduling budgets, and message-rate quotas have no trustworthy attribution
  or preemption contract yet. Queue-count backstops are in scope as resilience
  bounds, not as hostile-tenant isolation.
- **Sandbox primitives.** Module-loading capabilities, BIF
  filtering, and ETS quotas are not in scope.
- **DoS resistance against adversarial reduction-cost gaming.**
  DREAM assumes cooperative bytecode from the operator's own
  toolchain.

### Compiler-proven type facts: value-facts trusted, safety-facts not

The `Type` chunk carries the compiler's proven per-operand types, which the
JIT may consume to elide runtime guards (`docs/perf/ideal/type-chunk-
plumbing.md`). The trust line is by CONSEQUENCE of a wrong fact, not by
source:

- **Value-facts are TRUSTED.** A fact the JIT uses to elide a VALUE-level
  guard -- a fixnum tag test, an integer type test, an overflow check -- would,
  if wrong, produce a WRONG VALUE on an in-bounds register word, never an
  out-of-bounds access. Under the single-tenant per-crate-tier model the
  `.beam` came from the operator's own `erlc` (which ran `beam_validator`), so
  DREAM trusts these exactly as OTP's own loader trusts them. A version-trust
  gate (`dreamvm-ir::lower::type_chunk_version_trusted`) restricts this to
  Type-chunk versions whose semantics DREAM knows (v3/v4), mirroring OTP
  discarding v2 wholesale; an untrusted version degrades to no facts.
- **Safety-facts are NOT trusted.** A fact that would elide a MEMORY-SAFETY
  guard -- a bounds check on a tuple element, a binary index, a heap deref --
  does not inherit this trust: a wrong such fact is an out-of-bounds access,
  not merely a wrong value. Those guards stay, or the fact is used only for
  layout (a hint), unless the loader validates that specific claim. No current
  consumer elides a safety guard from a type fact.

## Distribution crates (v0.3+)

`dreamvm-distribution`, `dreamvm-node`, and downstream cluster
crates: trust authenticated peers (cookie-based) for protocol
claims about identity and framing.

In scope (when these crates ship):

- **Decoder-side validation.** Dist message headers, ETF wire
  shapes, atom cache references. Malformed messages surface as
  typed errors; the connection terminates with a structured
  reason.
- **Cookie authentication semantics where OTP defines them.**
  Inherited from `erly-cookie` and `erly-erldist`. DREAM does
  not invent a parallel auth scheme.
- **TLS dist as a v0.5 requirement.** Per the Phoenix LiveView
  acceptance test.

Out of scope:

- **Adversarial dist peer hardening.** A malicious peer with a
  valid cookie can do bad things to the local node; that is the
  OTP threat model too, and DREAM does not deviate.

## Same-access caveat

A user attacking themselves is out of scope. If the operator can
load arbitrary bytecode into the VM (and at v0.1-v0.4 they always
can), they have full access to anything the VM has access to. This
is the OTP model too.

## Single-tenant assumption hygiene (standing invariant)

The single-tenant trust posture is a deliberate scope choice, not a
license to bake per-process ambient assumptions into shared state.
`// single-tenant is fine` comments accrete and quietly encode
assumptions that would not hold under a future multi-VM / multi-tenant
test harness (a CONTINGENT axis, not a v0.7 one -- but the cost of the
cleanup scales with how long the comments sit).

Standing hygiene when touching code carrying such a comment:

- **Reclassify, do not multiply.** Each `// single-tenant is fine`
  should either become a real invariant statement (why it holds under
  per-VM isolation) or be removed. Do not copy the phrase into new code
  as a substitute for reasoning.
- **Audit new interp intercepts for a matching BIF-layer stub.** Every
  interpreter intercept is a future divergence surface; it needs a
  corresponding `#[interp_override_ok]` / BIF-layer stub so the two
  paths cannot drift silently. (See the "intercept fewer things"
  methodology note.)

Two related conventions owed a durable home in their crate docs (noted
here so they are not lost): the daemon **argv precedence table**
(`vm.args` + CLI flags + `--` passthrough + `--sys-config` + `dream.toml`
+ env) belongs in `docs/crates/dreamvm-config.md`; the **two-`Pid`-types
convention** (`dreamvm_term::Pid` packed vs `erly_symbols::Pid` raw, at
the `wants_process` macro, ideally with a compile-time param-type check)
belongs in `docs/crates/dreamvm-term.md`.
