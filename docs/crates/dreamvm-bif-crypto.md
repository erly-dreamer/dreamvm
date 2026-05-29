# dreamvm-bif-crypto

Status: ready
Milestone: v0.4 (A2); post-v0.4 audit (iodata hash/mac, low_entropy RNG error,
  oracle reason-checks, algorithm coverage)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of a curated subset of Erlang's `crypto` module. The
`crypto` module is used by OTP TLS (`ssl`), Phoenix.Token signing, and various
security-sensitive application paths. At v0.4 A2, the implemented subset covers
seven BIF groups. Cryptographic primitives are delegated to `ring` (audited,
maintained, no unsafe surface exposed by DREAM) and the RustCrypto ecosystem
(`sha2`, `sha3`, `ripemd`, `sm3`, `hmac`) for algorithms `ring` does not expose.

### Design background

OTP's `crypto` module is a NIF (`lib/crypto/c_src/crypto.c`) that wraps
OpenSSL. DREAM's equivalent wraps `ring` and the RustCrypto crates. The
canonical SHA-1 atom in OTP is `sha` (`lib/crypto/src/crypto.erl:704`:
`-type sha1() :: sha.`); DREAM accepts both `sha` and `sha1` and maps both
to the same digest.

### ADR 0003 disposition (hand-rolled dispatch)

This crate uses the same hand-rolled `BifFn`/`BifEntry`/shim dispatch pattern
as `dreamvm-bif-lists` and `dreamvm-bif-maps`. The `#[bif]` macro (ADR 0003)
is the long-term target; the macro sweep for v0.4 BIF crates lands as a
coordinated chunk. Engineering reason on record.

### ErasedResource::as_any (A2 addition)

A2 adds `as_any(&self) -> &dyn Any` to `ErasedResource` in `dreamvm-term`.
This enables typed downcast from `ResourceRef` in `hash_update`/`hash_final`
(OTP analog: `enif_get_resource` in `erl_nif.c`). The change is additive and
confined to three files: `dreamvm-term/src/resource.rs`,
`dreamvm-resources/src/resource.rs`, and `dreamvm-term/src/term.rs` (test).

## Scope (v0.4 A2 -- seven BIF groups shipped)

- `crypto:hash/2` -- one-shot hash. Algorithms: `sha`/`sha1`, `sha224`,
  `sha256`, `sha384`, `sha512`, `sha512_224`, `sha512_256`, `sha3_224`,
  `sha3_256`, `sha3_384`, `sha3_512`, `ripemd160`, `sm3`, `md5`.
  `blake2b`/`blake2s` return `notsup` (deferred; see below).
  `shake128`/`shake256` return `notsup` (use `hash_xof/3`).
  `badarg` on non-binary data; `notsup` on unknown algorithm.

- `crypto:hash_xof/3` -- extendable-output function hash. Algorithms:
  `shake128`, `shake256`. `OutputLength` is in bits (OTP semantics; verified
  against OTP 28.3: `byte_size(hash_xof(shake128, Data, N)) == N div 8`).
  `badarg` on non-binary data or non-integer length; `notsup` on non-XOF algo.
  OTP source: `lib/crypto/src/crypto.erl:hash_xof/3`.

- `crypto:mac/4` -- HMAC authentication code. `crypto:mac(hmac, Hash, Key, Data)`.
  Supported hash sub-types: same set as `crypto:hash/2` (excluding SHAKE).
  `cmac` and `poly1305` mac types return `notsup` (deferred; no consumer yet).
  OTP source: `lib/crypto/src/crypto.erl:mac/4`.

- `crypto:hash_init/1` -- start a streaming hash accumulator. Returns an opaque
  `Repr::Resource(ResourceRef)` term wrapping `HashStateResource`.
  OTP source: `lib/crypto/src/crypto.erl:hash_init/1`.

- `crypto:hash_update/2` -- feed data into a streaming hash. Copy-on-update:
  the original state is unchanged; a new resource term is returned.
  OTP source: `lib/crypto/src/crypto.erl:hash_update/2`.

- `crypto:hash_final/1` -- finalize a streaming hash and return the digest binary.
  Non-destructive: the resource is not closed.
  OTP source: `lib/crypto/src/crypto.erl:hash_final/1`.

- `crypto:strong_rand_bytes/1` -- N random bytes via `ring::rand::SystemRandom`.
  `badarg` on negative or non-integer N.

- Differential oracle entries for all shipped BIFs (ADR 0008; 50 entries total):
  hash/2, hash_xof/3, mac/4 all have deterministic oracle entries verified
  against OTP 28.3.

## Out of scope

### Out of domain

- **TLS (`ssl`) termination.** DREAM's TLS support lands in `dreamvm-bif-ssl` (v0.4+).
- **Public-key cryptography (RSA, ECDSA key generation).** Deferred to
  `dreamvm-bif-ssl` when TLS is the consumer.

### Deferred (with engineering reasons)

- **`blake2b` / `blake2s` algorithms.** Engineering reason: the `blake2`
  RustCrypto crate is not yet in the workspace dependency set. No Phoenix-path
  consumer requires it at v0.4. Lands in a future algorithm sweep alongside the
  `dreamvm-bif-ssl` crate when a concrete consumer exists.
- **`crypto:mod_pow/3` (bignum modular exponentiation).** Engineering reason:
  no current acceptance test requires it. `num-bigint` is already a workspace
  dep. Lands in the v0.4+ sweep when a Phoenix-path consumer exists.
- **`cmac` and `poly1305` MAC types.** Engineering reason: no current
  acceptance test exercises these. Only `hmac` is needed for Phoenix.Token.
- **`crypto:hash_init/update/final_xof` (streaming XOF).** Engineering reason:
  no current consumer. Adds complexity without a concrete driver. Deferred to
  v0.4+.
- **Full `crypto` module surface.** AES-GCM encryption, PBKDF2, curve
  arithmetic, etc. Defers to v0.4+ with `dreamvm-bif-ssl`.
- **OpenSSL backend.** `ring` + RustCrypto covers the v0.4 target.

## Definition of done (v0.4 A2 scope)

- [x] `crypto:hash/2` expanded to 14 algorithms (sha/sha1/sha224/sha256/sha384/sha512/sha512_224/sha512_256/sha3_224/sha3_256/sha3_384/sha3_512/ripemd160/sm3/md5).
- [x] `crypto:hash_xof/3` implemented (shake128, shake256; length in bits).
- [x] `crypto:mac/4` implemented (hmac type; all fixed-length hash algorithms).
- [x] `crypto:hash_init/1`, `hash_update/2`, `hash_final/1` implemented via `Repr::Resource`.
- [x] `ErasedResource::as_any` added to `dreamvm-term` to enable typed downcast.
- [x] Oracle entries expanded to 50 (up from 14 at v0.3); all verified against OTP 28.3.
- [x] Streaming hash oracle: copy-on-update test (branching) and equals-oneshot test.
- [x] Scope doc updated; deferred items documented with engineering reasons.
- [x] All workspace gates green (fmt / clippy / check-layers / cargo test).

## Performance budget

- **`crypto:hash/2` (SHA-256, 4KB input)**: within 1.5x of C BEAM on the same
  input; dominated by `ring` internals.
- **Benchmarks**: criterion harness lands at the B-chunk benchmark sweep.

## Test strategy

- **Differential oracle**: 50 entries in `tests/oracles/crypto_oracle.toml`
  against OTP 28.3, verified green. Coverage:
  - `crypto:hash/2`: 2 vectors (input + empty) for each of sha/sha1/sha256/sha512/
    sha3_256/sha3_512/md5 (v0.3) + sha224/sha384/sha512_224/sha512_256/sha3_224/
    sha3_384/ripemd160/sm3 (v0.4 new). Error entries: blake2b, blake3 (notsup).
  - `crypto:hash_xof/3`: shake128 and shake256, 2 vectors each.
  - `crypto:mac/4`: hmac over every fixed-length hash sub-type DREAM ships
    (sha/sha256/sha512/md5 + sha224/sha384/sha512_224/sha512_256/sha3_224/
    sha3_256/sha3_384/sha3_512/ripemd160/sm3), 1 vector each.
- **Constructed-input tests**: SHAKE via hash/2 raises notsup; non-XOF via
  hash_xof/3 raises notsup; cmac raises notsup; hmac with SHAKE raises notsup;
  hash_init with unknown algo; hash_update with non-resource; non-binary data;
  strong_rand_bytes error cases.
- **Streaming hash**: init->update->update->final equals one-shot; copy-on-update
  (branching from same state produces independent digests).
- **Exception class/reason verification**: the oracle test asserts both the
  exception class and the reason atom for every error entry (e.g. an entry
  marked `error:notsup` fails if DREAM raises `error:badarg`). The constructed-
  input error-path tests assert the reason atom directly.

## Known deviations from OTP

- **Reduction costs are fixed baselines, not proportional to input size.**
  Each crypto BIF charges a fixed reduction cost (e.g. `CRYPTO_HASH_COST = 10`,
  `CRYPTO_MAC_COST = 20` in `dispatch.rs`). OTP charges reductions proportional
  to the input data size: the C NIF calls `CONSUME_REDS(env, data)` with
  `reds = data.size / 10` (`lib/crypto/c_src/hash.c:162,234`), and the Erlang
  wrapper switches to a streaming path for inputs over `MAX_BYTES_TO_NIF = 20000`
  bytes (`lib/crypto/src/crypto.erl:349`). DREAM's fixed-cost model means a 4KB
  hash and a 1MB hash consume the same reduction budget.

  This does not change cryptographic output -- only when a process yields,
  which affects interleaving with other processes in multi-process scenarios.
  It is not observable from a single-process `.beam` file with deterministic
  output. A proportional reduction model is scheduler-fairness infrastructure
  and belongs with the scheduler crate, not here; it is deferred to the
  scheduler-fairness milestone rather than bolted onto BIF dispatch.

## Runtime stance

Sans-io. Pure computation over binary data. No async, no I/O beyond
`ring::rand::SystemRandom`. Layer-6 crate per ADR 0002.

## Dependencies (v0.4 A2 actual)

- `dreamvm-term` (path dep) -- `Term`, `Repr`, `ResourceRef`, `ErasedResource`.
- `dreamvm-error` (path dep) -- `Exception`.
- `dreamvm-bif-traits` (path dep) -- `BifRef`, `BifResolver`.
- `dreamvm-resources` (path dep) -- `Resource<T>` (used as pattern reference;
  streaming hash implements `ErasedResource` directly for typed downcast).
- `erly-symbols` (workspace dep) -- `Atom`.
- `ring` (workspace dep, `"0.17"`) -- SHA-1/256/512, CSPRNG, HMAC-SHA1.
- `sha2` (workspace dep, `"0.10"`) -- SHA-224, SHA-384, SHA-512/224, SHA-512/256.
- `sha3` (workspace dep, `"0.10"`) -- SHA3-224/256/384/512, SHAKE128/256.
- `ripemd` (workspace dep, `"0.1"`) -- RIPEMD-160.
- `sm3` (workspace dep, `"0.4"`) -- SM3 (GM/T 0004-2012).
- `hmac` (workspace dep, `"0.12"`) -- HMAC over any digest 0.10 hash.
- `digest` (workspace dep, `"0.10"`) -- `Digest` trait for uniform API.
- `tiny-keccak` (workspace dep, `"2.0"`, feature `sha3`) -- kept for
  backwards compat; sha3 crate now handles all SHA-3 variants.
- `md-5` (workspace dep, `"0.10"`) -- MD5.
