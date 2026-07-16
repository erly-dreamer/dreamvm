# Password hashing scheduling and marshalling

## Status

The release-blocking fairness work is implemented.

The BEAM-facing bcrypt hash/verify and Argon2 hash/verify functions run as
blocking native traps. Real-bytecode tests prove another BEAM process advances
while each operation runs, and killing a caller discards the worker result.
Tokio submissions have a per-VM admission bound; the no-runtime fallback also
has a fixed worker set and bounded queue. Saturation is `error:system_limit`.

The Argon2 NIF path now computes the KDF once and builds both raw hexadecimal
and PHC output from that result. Its buffers and memory-block array use
fallible reservation before initialization, mapping allocation failure to the
reference `ARGON2_MEMORY_ALLOCATION_ERROR` code.

Direct Rust APIs remain synchronous. That includes scrypt: DREAM has no pinned
BEAM-side scrypt NIF contract, so the VM does not invent one simply to route
work through this adapter.

See `docs/crates/dreamvm-bif-password.md` for the current compatibility and
test contract.

## Remaining measurement work

The remaining ideas are performance follow-ups, not correctness blockers:

- Measure bcrypt and Argon2 queue time, worker time, and per-VM concurrency
  without recording passwords, salts, or hashes.
- Benchmark low-cost test settings and application defaults before optimizing
  term marshalling; KDF work normally dominates these copies.
- Measure whether the general Tokio blocking-pool admission allowance is the
  right fit for memory-hard Argon2 workloads. A password-specific cap needs
  evidence and a clear configuration story.
- Consider faster hexadecimal encoding only if profiles show it matters.

## Compatibility edge to retain

The pinned Argon2 C implementation accepts arbitrary raw version integers.
RustCrypto exposes only versions 16 and 19. DREAM supports those package-used
versions and reports `-26` for other direct-MFA inputs; the durable follow-up is
tracked in `docs/process/backlog.md`.
