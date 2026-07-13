# ADR 0026 -- Optional C (OpenSSL) crypto backend for the exotic-parity tail

Status: accepted (2026-07-04)

Trigger: Daniel's #36 decision (2026-07-04): pure-Rust where a mature/audited
crate exists, THEN a feature-gated C backend for the residual OTP-29 surface
that no such crate can reach. This is DREAM's FIRST intentional C-library
dependency. Relates to ADR 0009 (perf-unsafe feature gate), ADR 0021
(necessary-FFI carve-out), ADR 0008 (differential oracle), ADR 0025 (the
native boundary is Rust-native; C `erl_nif` binary-compat stays out). Does not
weaken any of them.

## Context

The v0.7 bar is NO SURPRISES versus the `mise.toml`-pinned OTP 29: anything a
standard OTP 29 build does, DREAM does too. `dreamvm-bif-crypto` reaches that
bar for the entire mainline surface with a stack of mature, audited pure-Rust
crates (ring, RustCrypto `sha2`/`sha3`/`aes-gcm`/`p256`/`p384`/`p521`/`k256`,
`rsa`, `ed25519-dalek`, `x25519-dalek`) -- including the two shipped PQC
schemes, **ML-KEM** (FIPS 203, `ml-kem`) and **ML-DSA** (FIPS 204, `ml-dsa`),
both stable RustCrypto releases cross-verified against OTP.

What remains is a small tail that OTP 29 (built on OpenSSL 3.x) supports but no
pure-Rust crate covers at the project's stable-release maturity bar:

- **Brainpool EC curves** (`brainpoolP*r1`/`t1`) -- the `bp256`/`bp384` crates
  are RC-only on an incompatible EC stack; there is no `bp512`.
- **Binary / characteristic-2 EC curves** (`sect*`, `c2*`) -- GF(2^m)
  arithmetic; no maintained pure-Rust ECDSA backend exists.
- **Ed448** -- `ed448-goldilocks` is pre-release.
- **X448** -- no stable, maintained pure-Rust implementation is available.
- **RSA X9.31 signatures** -- the stable Rust RSA crates do not implement this
  legacy padding mode.
- **DSS / DSA** -- `dsa` 0.7 is stable but legacy; deferred as a pure-Rust dep.
- **SRP-3/6/6a** -- OTP accepts caller-supplied prime sizes and marks private
  and derived BIGNUM exponents `BN_FLG_CONSTTIME`. The current pure-Rust
  arbitrary-precision backend has no equivalent runtime-sized constant-time
  modular exponentiation API.
- **SLH-DSA** (FIPS 205) -- `slh-dsa` is RC-only.

Before this ADR every one of these returned an honest `notsup` (loud, never a
silent wrong answer). That is defensible parity-by-absence *only* when the
reference also cannot do it -- but OTP 29 CAN. So the tail is a real, if narrow,
surprise gap. None of these algorithms is exercised by standard OTP / Elixir /
Phoenix code, but "no surprises" is the bar.

Two ways to close it: wait for the pure-Rust crates to mature (unbounded), or
bind the same C library OTP itself uses (OpenSSL). The latter is available now
and is byte-for-byte the reference implementation.

## Decision

Adopt a **pure-Rust OR +C** posture, expressed as a per-crate, **default-OFF**
Cargo feature.

1. **The default build stays pure-Rust and single-binary.** `cargo build`
   pulls no C crypto, links no `libssl`, needs no C toolchain. The default
   surface is exactly what shipped before this ADR: the exotic tail returns
   `notsup`, matching a NIF-absent / algorithm-absent OTP build. Nothing about
   the default posture changes.

2. **Enabling the `c-openssl` feature ADDS capability, never changes existing
   answers.** `cargo build -p dreamvm-bif-crypto --features c-openssl` binds the
   `openssl` crate (OpenSSL 3.x) and routes the residual algorithms to it. Every
   algorithm the pure-Rust path already answers is untouched -- the C backend is
   consulted ONLY at the sites that would otherwise return `notsup`. The feature
   is purely additive. SRP uses the safe OpenSSL BIGNUM wrapper so its private
   exponent operations retain OTP's constant-time flags.

3. **Pure-Rust-first is a hard rule, not a preference.** An algorithm goes to
   the C backend ONLY if no mature, audited, stable-release pure-Rust crate
   covers it. ML-DSA and ML-KEM are the precedent: both were exotic PQC schemes,
   both shipped pure-Rust the moment a stable RustCrypto release existed, and
   neither is in the C backend. When a stable pure-Rust crate lands for a tail
   algorithm, it moves to the default build and leaves `c-openssl`.

4. **The C backend is a curated, closed set** -- the algorithms enumerated
   above, wired to the SAME `crypto:sign`/`verify`/`generate_key`/`compute_key`
   BIF surface. It is not a general FFI escape hatch and not a path to loading
   arbitrary `.so` files (ADR 0025 keeps general `erl_nif` binary-compat out).

5. **Differential discipline is unchanged (ADR 0008).** Each newly-closed
   algorithm is cross-verified against real OTP 29 vectors. Because OTP and the
   `c-openssl` build call the same OpenSSL, deterministic operations (Ed448)
   match byte-for-byte and randomized ones (ECDSA / DSA) cross-verify.

6. **`crypto:supports/*` tells the truth per build.** The exotic curves,
   `ec_gf2m`, and `dss` appear in `supports(curves)` / `supports(public_keys)`
   ONLY when `c-openssl` is compiled in, and only for the algorithms DREAM
   actually backs. Advertising is never wider than capability.

## Relationship to ADR 0009 and ADR 0021

ADR 0009 governs `unsafe` reached for a PERFORMANCE win: default-off feature
gate PLUS >=20% criterion evidence. This is not that -- there is nothing to
benchmark; the C backend is the ONLY implementation of these algorithms, not a
faster one. So the ADR-0009 benchmark bar does not apply, exactly as ADR 0021
carved out for necessary FFI.

ADR 0021 named **necessary-FFI unsafe** as a category distinct from perf-unsafe:
a C-ABI call that is the only way to implement an observable OTP behaviour, with
no safe wrapper available. The `c-openssl` backend is the same category at the
level of a whole dependency: OpenSSL is the only extant implementation of these
algorithms that clears the maturity bar. Two differences from the ADR-0021
trigger (`inet` raw sockopts) shape the mechanism:

- **We write no `unsafe` ourselves.** The `openssl` crate is a safe, widely-used
  wrapper; its `unsafe` is internal and audited upstream. `dreamvm-bif-crypto`
  keeps `unsafe_code = "forbid"`; no `#[allow(unsafe_code)]` module is needed.
  The ADR-0021 pattern (isolate `unsafe` to one audited module) is satisfied
  vacuously -- the FFI unsafety lives entirely behind the crate boundary.
- **It IS default-off**, unlike the ADR-0021 raw-sockopt path which had to be
  always-on to preserve drop-in parity. The difference is deliberate: raw
  sockopts add no dependency and no toolchain cost, so gating them off would
  only break parity for nothing. The C crypto backend adds a heavyweight C
  dependency and a build-time toolchain requirement, so the cost/benefit
  inverts: the DEFAULT must stay pure-Rust/single-binary, and operators who need
  the exotic tail opt in with full knowledge of the cost.

The code that calls `openssl` cites this ADR and ADR 0021 at the module boundary.

## The cost (stated plainly)

Enabling `c-openssl` is not free, and the ADR does not pretend otherwise:

- **Build requirement.** `libssl`/`libcrypto` (OpenSSL 3.x) development headers
  and a C toolchain must be present at build time; the produced binary links
  `libcrypto` dynamically (or statically if `openssl` is built vendored). The
  default single-binary, zero-C-toolchain build story is lost for that build.
- **Supply-chain surface.** OpenSSL is a large C codebase with its own CVE
  history. A `c-openssl` build inherits libcrypto's memory-safety risk for the
  whole process -- the exact risk the pure-Rust default avoids. This is the
  strongest argument for keeping it OFF by default.
- **Maintenance.** The `openssl`/`openssl-sys` crates and the underlying library
  must be tracked for security updates; the differential vectors must be
  regenerated on an OTP/OpenSSL bump like every other oracle.
- **Version coupling.** The set of curves the backend can reach is bounded by
  what the `openssl` crate's `Nid` table and the linked OpenSSL build expose,
  which may be a subset of what a given OTP build advertises (see Consequences).

The upside is bounded and concrete: absolute OTP-29 parity for a documented,
closed set of legacy/exotic algorithms, on demand, without waiting on the
pure-Rust ecosystem.

## Consequences

- `dreamvm-bif-crypto` gains an optional `openssl` dependency behind the
  `c-openssl` feature. Default builds and the CI default gate are byte-identical
  to before. The feature build is validated separately (build + clippy + the
  differential test suite) so the C path cannot rot silently.
- Newly reachable under `c-openssl`: ECDSA + ECDH over the full brainpool set
  (`brainpoolP160/192/224/256/320/384/512 r1|t1`) and the binary (`sect*`/`c2*`)
  curves; X448 key generation/agreement; RSA X9.31 sign/verify; Ed448
  sign/verify/generate; DSS/DSA sign/verify/generate. Advertised in the relevant
  `supports` category only in that build (`+ ec_gf2m`, `+ dss`,
  `+ rsa_x931_padding`, and `+ srp`). (The `P160/192/224` sizes were closed
  after this ADR's initial draft -- see the correction below.)
- **Brainpool `P160/192/224` ARE backed** (corrects this ADR's original draft,
  which listed them as `notsup`). The `openssl` crate omits typed `Nid` constants
  for them, but `Nid::from_raw` -- a safe `const fn` -- fed the stable OpenSSL
  numeric NIDs (obj_mac.h `921..926`) reaches `EC_GROUP_new_by_curve_name` with
  no `unsafe` and no new crate surface. The missing typed `Nid` was never a hard
  blocker; only SLH-DSA truly needs a binding the ecosystem does not yet provide.
- **Still `notsup` even with `c-openssl`: SLH-DSA** (FIPS 205, the 12
  `slh_dsa_sha2_*` / `slh_dsa_shake_*` parameter sets OTP 29 advertises). Neither
  path reaches it. The `openssl` 0.10 crate exposes no safe SLH-DSA binding
  (OpenSSL 3.5+ implements it only via the name-based EVP_PKEY provider API, which
  the Rust wrapper does not surface); closing it there would require hand-written
  raw `openssl-sys` EVP FFI, a non-trivial unsafe surface this curated backend
  deliberately does not open. The pure-Rust `slh-dsa` crate is still pre-release
  (`0.2.0-rc.5` as of 2026-07) -- exactly the maturity gate `ml-dsa` had to clear
  (stable `0.1.1`) before it shipped pure-Rust, so it is deferred by the same
  pure-Rust-first rule (Decision point 3), NOT routed to the C backend. This is
  parity-by-absence-of-binding: documented, not silent, and closed the moment the
  `slh-dsa` crate reaches a stable release (default build) -- an `openssl`-crate
  binding would be a fallback, but the stable pure-Rust crate is the expected
  path. No standard OTP/Elixir/Phoenix code exercises SLH-DSA.
- The precedent is set for a *second* curated C backend under the same posture:
  the `re` PCRE2-exotic residue behind a `c-pcre2` (libpcre2) feature references
  this ADR as its governing decision.
- Pre-1.0, the feature name and the exact algorithm set may still change; the
  posture (default-off, pure-Rust-first, additive-only, honest advertising) is
  the stable part.
