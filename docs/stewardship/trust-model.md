# Trust model

What DREAM's crates protect, what they do not protect against, and
how those choices shape design and triage.

The trust model is per-tier and per-milestone. v0.1-v0.4 target the
single-tenant deployment shape (a user running their own bytecode
on their own machine); v0.5+ adds multi-tenant hardening per
`~/projects/dreamvm-docs/multi-tenant-security/`.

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

Out of scope (pre-v0.5):

- **Adversarial-bytecode hardening.** Caps tuned to defeat an
  attacker constructing malicious `.beam` files are not the v0.1-
  v0.4 bar. v0.5+ multi-tenant work adds this.
- **Cryptographic verification of `.beam` files.** BEAM files
  carry no signature; DREAM does not invent one. Module signing
  for hot reload provenance lands per
  `~/projects/dreamvm-docs/code-server/` at v0.3+.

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

Out of scope (pre-v0.5):

- **Resource limits per process.** Memory caps, reduction quotas,
  and message-rate limits are multi-tenant primitives that land
  v0.5+. v0.1-v0.4 trust the operator to size the workload.
- **Sandbox primitives.** Module-loading capabilities, BIF
  filtering, and ETS quotas are v0.5+.
- **DoS resistance against adversarial reduction-cost gaming.**
  A v0.1 process running a hand-crafted loop that exploits a
  reduction-accounting bug is not a v0.1 threat model. v0.5+
  hardens this; v0.1-v0.4 assume cooperative bytecode.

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

- **Adversarial dist peer hardening pre-v0.5.** A malicious peer
  with a valid cookie can do bad things to the local node; that
  is the OTP threat model too, and DREAM does not deviate.

## Multi-tenant deployment (v0.5+)

Out of scope for v0.1-v0.4. The full multi-tenant model lives in
`~/projects/dreamvm-docs/multi-tenant-security/`. The v0.5+ work
includes:

- Per-tenant atom partitioning.
- ETS quotas per tenant.
- Reduction budgets per tenant.
- Audit log integration.
- Sandbox policies (BIF filtering, module-load capabilities).
- SOC2 / HIPAA / GDPR compliance posture.

Until v0.5 lands, deployments with adversarial workloads should
deploy DREAM in single-tenant mode (one tenant per VM instance).

## Same-access caveat

A user attacking themselves is out of scope. If the operator can
load arbitrary bytecode into the VM (and at v0.1-v0.4 they always
can), they have full access to anything the VM has access to. This
is the OTP model too.
