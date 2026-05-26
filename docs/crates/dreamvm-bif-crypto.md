# dreamvm-bif-crypto

Status: in progress (B4: hash/2 + strong_rand_bytes/1 shipped; streaming deferred)
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of a curated subset of Erlang's `crypto` module: binary
I/O operations, bignum arithmetic, and streaming hash functions via the
`Resource<HashState>` pattern from `dreamvm-resources`. The `crypto` module is
used by OTP TLS (`ssl`), Phoenix.Token signing, and various security-sensitive
application paths. At v0.3, the implemented subset covers the hashing and HMAC
operations most commonly called by Phoenix's session and token signing paths.
Cryptographic primitives are delegated to the `ring` crate (audited, maintained,
no unsafe surface exposed by DREAM).

### Design background

OTP's `crypto` module is a NIF (`lib/crypto/c_src/crypto.c`) that wraps OpenSSL.
DREAM's equivalent wraps `ring` instead. The `Resource<HashState>` pattern
(`dreamvm-resources`) allows streaming hash state to cross BIF call boundaries
without heap-copying the entire state on each update: the state lives behind an
`Arc`-reference-counted `Resource` handle, and the BEAM process holds an opaque
`Term::Resource` pointing to it. This matches OTP's `crypto_ref` type.

## Scope

- Hash BIFs: `crypto:hash/2` (SHA-256, SHA-512, SHA3-256, Blake2b via `ring`).
- HMAC BIFs: `crypto:mac/4` for HMAC-SHA256 and HMAC-SHA512.
- Streaming hash: `crypto:hash_init/1`, `crypto:hash_update/2`,
  `crypto:hash_final/1` via `Resource<HashState>`.
- Bignum: `crypto:mod_pow/3` via `num-bigint`.
- Binary helpers: `crypto:strong_rand_bytes/1` via `ring::rand`.
- Differential oracle entries for each BIF (ADR 0008; hash output is
  deterministic; `strong_rand_bytes` oracle covers return shape only).

## Out of scope

### Out of domain

- **TLS (`ssl`) termination.** The `ssl` OTP application wraps crypto; DREAM's
  TLS support lands in `dreamvm-bif-ssl` (v0.4+).
- **Public-key cryptography (RSA, ECDSA key generation).** `crypto:generate_key`
  and key serialization. Out of domain for this crate; deferred to `dreamvm-bif-ssl`
  when TLS is the consumer.

### Deferred (with engineering reason)

- **Full `crypto` module surface.** The v0.3 subset covers what Phoenix.Token
  and Plug.Session require. The remainder (AES-GCM encryption, PBKDF2, curve
  arithmetic) defers to v0.4 with `dreamvm-bif-ssl`. Engineering reason: implement
  what the acceptance test exercises; do not build a crypto library before a
  consumer exists.
- **OpenSSL backend.** `ring` covers the v0.3 target. If OTP-compat requires
  specific OpenSSL behavior that `ring` does not expose, an OpenSSL binding
  lands v0.4+. Engineering reason: `ring` is the correct starting point; it is
  audited and has a clean Rust API.

## Definition of done

- [ ] Hash and HMAC BIFs implemented and passing oracle.
- [ ] Streaming hash via `Resource<HashState>` working end-to-end.
- [ ] `crypto:strong_rand_bytes/1` returning correct byte length.
- [ ] `crypto:mod_pow/3` correct against OTP on test vectors.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.
- [ ] Oracle entries committed.

## Performance budget

- **`crypto:hash/2` (SHA-256, 4KB input)**: within 1.5x of C BEAM on the same
  input; dominated by `ring` internals.
- **Streaming hash update**: O(1) per update call; no heap copy of state.
- **Benchmarks**: criterion harness for hash throughput at B-chunk.

## Test strategy

- **Differential oracle**: deterministic hash outputs and HMAC values verified
  against pinned OTP for known test vectors.
- **Constructed-input tests**: wrong-algorithm atom (`badarg`); empty input; large
  input boundary.
- **Real fixtures**: Phoenix.Token signing integration via `.beam` files.

## Runtime stance

Sans-io. Pure computation over binary data. No async, no I/O. Layer-6 crate per
ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, binary term representation.
- `dreamvm-resources` (path dep) -- `Resource<T>` for `HashState` handle.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.
- `ring` (workspace dep, `"0.17"`) -- cryptographic primitives.
- `num-bigint` (workspace dep, `"0.4"`) -- bignum for `mod_pow`.

## Open questions

- Does `ring` expose the algorithm set OTP's `crypto` module documents for
  hash/HMAC (SHA3-256, Blake2b)? Verify against `ring`'s feature list at
  B-chunk start. If not, use the `sha3` / `blake2` crates as supplements.
