# 0013: Hash-crate adoption

Status: Accepted
Date: 2026-05-10

## Context

Three crates currently defer hash verification with the same
engineering reason: no rizer crate has yet committed the
workspace to a hash-crate dependency, and picking one
unilaterally would commit the workspace to a default without
evidence.

- `rizer-dets` defers v9(c) header MD5 verification.
- `rizer-disk-log` defers per-large-entry MD5 verification
  (entries `>= 65528` bytes carry a 16-byte MD5 in the item
  header that the v0.1 reader extracts but does not verify).
- `rizer-ets-snapshot` defers trailer MD5 verification (the
  `{md5, Digest}` trailer field is exposed as `[u8; 16]` but
  the digest is not recomputed against the header + objects).

The plan.md "MD5-deferral / hash-crate ADR" open question
named the trigger as "the third deferring crate." That trigger
fired with rizer-ets-snapshot in the 2026-05-10 session.

The audit also surfaced existing hash use the workspace had
not centralised:

- **`rizer-erldist`** depends on `md-5 = "0.10"` (from
  `RustCrypto/hashes`) for the BEAM distribution
  challenge-response handshake. The OTP formula is
  `md5(cookie_bytes ++ integer_to_list(challenge))`. This is
  a load-bearing dependency that has been in the workspace
  since rizer-erldist v0.1 shipped; the deferring crates
  picked their language without knowing the precedent
  existed.
- **`rizer-beam-format`** does not currently hash. The BEAM
  module-checksum attribute (the MD5 of the source-derived
  forms list, recorded in the `Attr` chunk) is exposed as
  raw bytes; verification has not been wired in.

The audit closes the question: the workspace is already
committed to `md-5 = "0.10"`. The ADR ratifies the precedent
rather than introducing a new one.

The broader question -- which hash crates are appropriate for
which BEAM-side concerns -- is worth answering now while we
have all three deferring crates open at once. BEAM tooling
needs MD5 in multiple places (dist auth, ETS/DETS/disk_log
integrity, BEAM module checksums); SHA-1 may surface for
older interop concerns; SHA-256 / SHA-512 may surface for
newer integrity concerns; blake3 is appropriate for
performance-critical caching where wire-format compatibility
is not a concern. Naming the policy avoids relitigating it
each time.

## Decision

**MD5: `md-5 = "0.10"` from RustCrypto.** Already in use by
`rizer-erldist`. Adopt as the workspace consensus for
MD5-typed hashing. Use the `Digest` trait API; do not
hand-roll an MD5 implementation. New crates that need MD5
add `md-5 = { workspace = true }` to their Cargo.toml; the
workspace `Cargo.toml` declares the version once.

**SHA-1, SHA-2: `sha1`, `sha2` from RustCrypto** when needed.
Both are part of the same `RustCrypto/hashes` family as
`md-5`; the `Digest` trait API is consistent. SHA-1 is
appropriate for Erlang dist legacy (older OTP versions
exchanged SHA-1 challenge values in some flows), git-style
content addressing if a consumer ever needs it, and any
explicit OTP-source-cited use. SHA-256 is appropriate for
forensic-integrity work (BEAM forensic tools may want
stronger hashes than MD5), package signing if release
construction ever surfaces it, and any explicit OTP-source-
cited use. Neither is currently a dependency; they land when
the first consuming crate needs them.

**Blake3: `blake3` crate when needed.** Appropriate for
performance-critical caching paths internal to rizer where
the hash never crosses a wire-format boundary (e.g.
content-addressing cached parser outputs in a future
salsa-flavoured layer). Not appropriate for OTP interop:
OTP does not speak blake3; using it where MD5 / SHA is the
canonical reference would force consumers to translate.

**Ring: declined.** `ring` is a cryptographic library aimed
at TLS / signature primitives; for Erlang-distribution
challenge-response and file-format integrity hashes the
RustCrypto family is the closer match (smaller surface, more
focused crates per algorithm, easier to depend on a single
algorithm). If a future TLS or asymmetric-signature need
surfaces, `ring` may earn its place then.

**The selection rule for new use sites.** When a crate needs
a hash:

1. If the OTP source / ETF spec / dist protocol cites a
   specific algorithm by name, use that algorithm. The
   reference is canonical; substituting is fabrication.
2. If the algorithm is implementation choice (e.g. an internal
   cache key), use blake3 unless the cache values cross a
   wire-format boundary, in which case use whatever the
   wire format dictates.
3. Foundation crates (layer 1-3) prefer the lowest-friction
   dependency that satisfies the requirement. Adding
   `md-5` to a layer-2 crate is fine; adding the full
   `ring` to satisfy a 4-byte digest concern is overweight.

## Consequences

- **Workspace `Cargo.toml`** declares `md-5 = "0.10"` once;
  consumer crates depend via `{ workspace = true }`. Adding
  the workspace declaration is the small piece of mechanical
  setup the retrofit chunk handles.
- **Three deferring crates retrofit cleanly.** rizer-disk-log
  gains per-large-entry MD5 verification. rizer-dets gains
  v9(c) header MD5 verification. rizer-ets-snapshot gains
  trailer MD5 verification with `verify_md5(&self) ->
  Result<bool, _>`. Each of the three updates its scope-doc
  Deferred section to remove the entry and adds unit tests
  using known-good fixtures.
- **rizer-beam-format gains a candidate retrofit too.** The
  module-checksum attribute the `Attr` chunk carries can be
  verified against `md5(forms_list_etf_bytes)`. Whether to
  do that retrofit at the same time depends on the
  scope-doc author's judgement; the ADR establishes the
  policy, the retrofit chunk decides the prioritisation.
- **Future hash use sites have a written rule.** A consumer
  needing SHA-256 for forensic-integrity work, or blake3 for
  caching, has the policy in front of them rather than
  relitigating the decision per-crate.
- **No backward-compatibility concerns.** rizer-erldist
  already uses `md-5`; moving its declaration to the
  workspace level is mechanical. The retrofit adds
  capabilities (verify_md5 methods); it does not change
  existing API surfaces.
- **Dependency-tree footprint.** `md-5` is a small,
  zero-dep crate (well, depends on `digest` and a couple of
  utility crates from the RustCrypto family). The dependency
  tree gain from this ADR is tiny.
- **Documentation churn.** plan.md's MD5-deferral open
  question is removed. Three scope docs have their Deferred
  entries pruned. The hash-related Open question entries in
  the affected scope docs gain a "resolved per ADR 0013"
  note where they exist.

## What this does not say

This ADR does not adopt any specific KDF, AEAD, or
asymmetric-signature crate. Those concerns do not currently
exist in the workspace; they would land in their own ADR
when needed.

This ADR does not require the retrofit to land in the same
commit as the ADR itself. The ADR establishes policy; the
retrofit is execution. Splitting them is fine if the
retrofit needs more deliberate scope-doc updating per
deferring crate.

This ADR does not say MD5 is cryptographically appropriate
for adversarial-input scenarios. It is not -- the trust
model in `docs/stewardship/trust-model.md` is explicit that
we are not defending against adversarial inputs at format-
crate boundaries. MD5 is appropriate here because the
inputs are user-supplied artifacts from the user's own
toolchain and the verification answers "did this file
survive transit / disk corruption" rather than "is this
file genuine."
