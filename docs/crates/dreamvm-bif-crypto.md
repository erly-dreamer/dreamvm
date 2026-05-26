# dreamvm-bif-crypto

Status: in progress (B4: hash/2 + strong_rand_bytes/1 shipped; streaming deferred)
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of a curated subset of Erlang's `crypto` module. The
`crypto` module is used by OTP TLS (`ssl`), Phoenix.Token signing, and various
security-sensitive application paths. At v0.3, the implemented subset covers
the two BIFs exercised by the current acceptance-test path. Cryptographic
primitives are delegated to `ring` (audited, maintained, no unsafe surface
exposed by DREAM) with supplemental crates for algorithms `ring` does not
expose.

### Design background

OTP's `crypto` module is a NIF (`lib/crypto/c_src/crypto.c`) that wraps
OpenSSL. DREAM's equivalent wraps `ring` instead. The canonical SHA-1 atom in
OTP is `sha` (`lib/crypto/src/crypto.erl:704`: `-type sha1() :: sha.`); DREAM
accepts both `sha` and `sha1` and maps both to the same digest.

### ADR 0003 disposition (hand-rolled dispatch)

This crate uses the same hand-rolled `BifFn`/`BifEntry`/shim dispatch pattern
as `dreamvm-bif-lists` and `dreamvm-bif-maps`. The `#[bif]` macro (ADR 0003)
is the long-term target, but the v0.3 set of new BIF crates ships hand-rolled
dispatch as the smallest viable surface while the macro's `wants_process = true`
extension (needed for process-touching BIFs) is still in flight. A single 2-BIF
crate adopting the macro in isolation, while all peer crates use the same
hand-rolled pattern, would be premature and inconsistent. The macro sweep for
v0.3 BIF crates lands as a coordinated chunk once the macro feature set is
stable. Engineering reason on record.

## Scope (v0.3 -- two BIFs shipped)

- `crypto:hash/2` -- one-shot hash; algorithms: `sha` (canonical OTP SHA-1
  atom), `sha1` (alias), `sha256`, `sha512`, `md5`, `sha3_256`, `sha3_512`.
  `blake2b` returns `notsup` (deferred; see below). `badarg` on non-binary
  data; `notsup` on unknown algorithm.
- `crypto:strong_rand_bytes/1` -- N random bytes via `ring::rand::SystemRandom`.
  `badarg` on negative or non-integer N.
- Differential oracle entries for each shipped BIF (ADR 0008; hash output is
  deterministic; `strong_rand_bytes` oracle covers return shape only).

## Out of scope

### Out of domain

- **TLS (`ssl`) termination.** The `ssl` OTP application wraps crypto; DREAM's
  TLS support lands in `dreamvm-bif-ssl` (v0.4+).
- **Public-key cryptography (RSA, ECDSA key generation).** `crypto:generate_key`
  and key serialization. Out of domain for this crate; deferred to
  `dreamvm-bif-ssl` when TLS is the consumer.

### Deferred (with engineering reasons)

- **HMAC BIFs (`crypto:mac/4`).** Engineering reason: no current acceptance
  test exercises HMAC directly. Lands in the v0.3+/v0.4 Phoenix.Token sweep
  when a concrete consumer exists. "We might need this someday" is not a
  sufficient reason to build it now.
- **Streaming hash (`crypto:hash_init/1`, `hash_update/2`, `hash_final/1`).**
  Engineering reason: streaming state requires a `Repr::Resource(ResourceRef)`
  variant in `dreamvm-term::Repr`. That addition forces match-arm updates
  across every crate that pattern-matches on `Repr` (interp, sched, bif-erlang,
  bif-lists, bif-maps, bif-jiffy, persistent-term, code-server, etc.). With
  v0.3's high in-flight chunk count this is a coordination hazard. Lands in a
  v0.3+ sub-chunk or at v0.4 when the Term refactor cycle is open.
- **`crypto:mod_pow/3` (bignum modular exponentiation).** Engineering reason:
  no current acceptance test requires it. Lands alongside HMAC in the v0.4
  sweep when a Phoenix-path consumer exists. `num-bigint` is already a workspace
  dep for when this lands.
- **`blake2b` algorithm.** Engineering reason: the `blake2` RustCrypto crate
  exists but is not yet in the workspace dependency set. Adding it in isolation
  for a single algorithm is premature; it belongs in the v0.3+/v0.4 algorithm
  sweep when broader Phoenix-needed crypto algorithms are added together and the
  workspace dep footprint is reviewed as a unit.
- **Full `crypto` module surface.** AES-GCM encryption, PBKDF2, curve
  arithmetic, etc. Defers to v0.4+ with `dreamvm-bif-ssl`. Engineering reason:
  implement what the acceptance test exercises; do not build a crypto library
  before a consumer exists.
- **OpenSSL backend.** `ring` covers the v0.3 target. If OTP-compat requires
  specific OpenSSL behaviour that `ring` does not expose, an OpenSSL binding
  lands v0.4+. Engineering reason: `ring` is the correct starting point; it is
  audited and has a clean Rust API.

## Definition of done (v0.3 reduced scope)

- [x] `crypto:hash/2` implemented; algorithms sha/sha1/sha256/sha512/md5/sha3_256/sha3_512 passing oracle.
- [x] `crypto:strong_rand_bytes/1` returning correct byte length.
- [x] Oracle entries committed (`tests/oracles/crypto_oracle.toml`).
- [x] Scope doc updated to v0.3 reality; deferred items documented with engineering reasons.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **`crypto:hash/2` (SHA-256, 4KB input)**: within 1.5x of C BEAM on the same
  input; dominated by `ring` internals.
- **Benchmarks**: criterion harness lands at the B-chunk benchmark sweep.

## Test strategy

- **Differential oracle**: 14 entries in `tests/oracles/crypto_oracle.toml`
  against OTP 28.3, verified green by `cargo xtask gen-crypto-oracle`
  (spot-checks `sha256("abc")`, `sha256("")`, `sha3_256("abc")`). Coverage:
  `crypto:hash/2` with SHA-256, SHA-512, SHA-1, MD5, SHA3-256, SHA3-512
  algorithms (2 test vectors each: known input + empty input); 2 error
  entries for unsupported algorithms (`ripemd160`, `blake2b`) that raise
  `error:notsup`; SHA-1 entries cover both `sha` (OTP canonical) and `sha1`
  atom forms.
- **Oracle gap (v0.3 scope boundary)**: HMAC BIFs (`crypto:mac/4`),
  streaming hash BIFs (`hash_init/1`, `hash_update/2`, `hash_final/1`),
  bignum (`mod_pow/3`), and other crypto surface are not shipped at v0.3
  per the Definition of done. Oracle entries land with the implementations
  at v0.4.
- **Constructed-input tests**: wrong-algorithm atom (`notsup`); non-binary
  data (`badarg`); `strong_rand_bytes` error cases.
- **Exception class/reason verification**: v0.3 limitation -- the oracle
  test confirms an exception is raised but cannot verify the class/reason
  atom without an `AtomInterner`. Full class/reason check lands at v0.4
  alongside the harness atom support extension.

## Runtime stance

Sans-io. Pure computation over binary data. No async, no I/O beyond
`ring::rand::SystemRandom`. Layer-6 crate per ADR 0002.

## Dependencies (v0.3 actual)

- `dreamvm-term` (path dep) -- `Term`, binary term representation.
- `dreamvm-error` (path dep) -- `Exception`.
- `dreamvm-bif-traits` (path dep) -- `BifRef`, `BifResolver`.
- `erly-symbols` (workspace dep) -- `Atom`.
- `ring` (workspace dep, `"0.17"`) -- SHA-256, SHA-512, SHA-1, CSPRNG.
- `tiny-keccak` (per-crate pin, `"2.0"`, feature `sha3`) -- SHA3-256, SHA3-512.
  Not yet a workspace dep; added in the algorithm sweep alongside `blake2`.
- `md-5` (per-crate pin, `"0.10"`) -- MD5.
  Not yet a workspace dep; added in the algorithm sweep alongside `blake2`.
