# dreamvm-bif-password

Status: ready
Milestone: v0.6 (no-C-NIF-ABI password hashing for production Phoenix auth)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Native Rust password-hashing primitives for DREAM's no-C-NIF-ABI strategy.
Real Phoenix/Elixir authentication (`mix phx.gen.auth`, the dominant path)
depends on password-hashing libraries that ship as C NIFs: `:bcrypt_elixir`
(the `phx.gen.auth` default) and `:argon2_elixir`. DREAM has no C-NIF ABI,
so any code that calls `erlang:load_nif/2` for these libraries raises at
runtime, breaking the most common Elixir auth flow.

This crate delivers the native computation layer. A separate, subsequent
interception chunk in `dreamvm-interp` will intercept the community-library
NIF-stub MFAs (e.g. `bcrypt_nif:*`, `argon2` NIF entries) and route them to
this crate's implementations -- the same dispatch-intercept pattern used for
`prim_file`, `init`, and `code`. That follow-up chunk pins the exact NIF MFAs
empirically against the hex packages at their locked versions (do not fabricate
arities from memory; `mix deps.get` and read the `*_nif.ex` / `*_nif.erl`
source). This crate ships independently of that wiring.

## Layer

Layer 6. Same tier as `dreamvm-bif-crypto`, `dreamvm-bif-lists`,
`dreamvm-bif-maps`. Pure sans-io computation: no async, no I/O, no OS
interaction beyond the OS entropy source (used by the `rand` crate for
random salt generation). Depends downward on:

- `dreamvm-term` (layer 4)
- `dreamvm-error` (layer 5)
- `dreamvm-bif-traits` (layer 5)

## Algorithms

### Argon2id

The OWASP-recommended default for new applications. Combines the
cache-filling and side-channel resistance of Argon2i and Argon2d.

Backend: `argon2` 0.5 crate (RustCrypto). Produces and parses the standard
PHC string format:

```
$argon2id$v=19$m=19456,t=2,p=1$<salt-base64>$<hash-base64>
```

Default parameters (OWASP minimum recommendation, 2023):
- `m` = 19456 (19 MiB memory cost)
- `t` = 2 (time cost / iterations)
- `p` = 1 (parallelism)
- Salt: 16 bytes, randomly generated per hash

These are the defaults the `argon2` crate uses when constructed via
`Argon2::default()` with `Algorithm::Argon2id` and `Version::V0x13`.

RFC 9106 test vectors are used for the KAT suite.

### bcrypt

The `phx.gen.auth` default algorithm. Widely deployed; `$2b$` prefix
identifies Bcrypt_Extended (the OpenBSD-originated variant).

Backend: `bcrypt` 0.16 crate. Produces and parses the standard
`$2b$<cost>$<22-char-salt><31-char-hash>` format. Default cost: 12.

The `bcrypt` crate produces `$2b$` hashes and also accepts `$2a$` for
verification (both are valid Bcrypt variants). The `:bcrypt_elixir` community
library produces `$2b$` hashes at the default cost. DREAM's output is
byte-for-byte the same format, satisfying the cross-VM credential round-trip
requirement.

### scrypt

Recommended as a memory-hard alternative where Argon2id is not available.

Backend: `scrypt` 0.11 crate (RustCrypto). Produces and parses the standard
PHC string format:

```
$scrypt$ln=<log2-n>,r=<r>,p=<p>$<salt-base64>$<hash-base64>
```

Default parameters (`scrypt::Params::recommended()`):
- `ln` = 17 (N = 131072; log2)
- `r` = 8
- `p` = 1
- Salt: 32 bytes, randomly generated per hash
- Output: 64 bytes

## Output-format fidelity contract

All three algorithms produce and verify the standard formats used by the
corresponding Elixir community libraries:

- Argon2id: standard PHC string (`$argon2id$v=19$...`); compatible with
  `:argon2_elixir` and the `argon2` Rust crate.
- bcrypt: standard `$2b$` string; compatible with `:bcrypt_elixir`.
- scrypt: standard PHC string (`$scrypt$...`); compatible with the `scrypt`
  crate and the PHC format used by `:ex_bcrypt` and related tooling.

A password hash produced by DREAM verifies on C BEAM (with the community
libraries loaded) and vice versa. This is the cross-VM credential round-trip
invariant: a password DB must survive a VM swap.

## Public surface

Plain `pub` functions; not registered in a `BIF_REGISTRY` at this layer.
BIF registration (with MFA interception) is the responsibility of the
follow-up dispatch chunk in `dreamvm-interp`. The primitive functions are:

- `hash_argon2id(password, params) -> Result<String, PasswordError>`
- `verify_argon2id(password, hash_str) -> Result<bool, PasswordError>`
- `hash_bcrypt(password, cost) -> Result<String, PasswordError>`
- `verify_bcrypt(password, hash_str) -> Result<bool, PasswordError>`
- `hash_scrypt(password, params) -> Result<String, PasswordError>`
- `verify_scrypt(password, hash_str) -> Result<bool, PasswordError>`

Verification functions use constant-time comparison as provided by the
underlying RustCrypto and `bcrypt` crate implementations.

## Deferred: dispatch-level NIF interception

The next implementation chunk intercepts the community-NIF MFAs at the
interpreter dispatch level. The target MFAs are, approximately:

- `:bcrypt_elixir` / `bcrypt_nif`: the `hash_password`, `check_password`,
  and related NIF stubs. Exact module, function names, and arities must be
  pinned by running `mix deps.get bcrypt_elixir` and reading
  `deps/bcrypt_elixir/lib/bcrypt/base.ex` + the NIF registration in
  `src/bcrypt_nif.erl` or equivalent at the locked hex version.

- `:argon2_elixir` / `argon2` NIF stubs: similarly, the exact MFAs must be
  read from `deps/argon2_elixir/lib/argon2/base.ex` and the NIF registration
  at the locked version.

The interception wiring belongs in `dreamvm-interp` (layer 7); this crate
(layer 6) provides the compute surface only.

## Test strategy

Round-trip tests (hash then verify within DREAM) for all three algorithms.

Known-answer tests (KAT) against published reference vectors:

- **Argon2id**: RFC 9106 Section 5 test vector (argon2id, p=4, t=3, m=32,
  password `"password"`, salt `"somesalt"`, secret `""`, data `""`). The
  output hash is fixed per the RFC; DREAM's `argon2` crate reproduces it.

- **bcrypt**: Published OpenBSD test vectors for `$2b$` at cost 6 and 12.
  Widely reproduced in test suites; DREAM's `bcrypt` crate output matches
  byte-for-byte.

- **scrypt**: RFC 7914 Section 12 test vectors. The `scrypt` crate's output
  on the RFC inputs matches the published hex.

Constant-time verify: the `bcrypt` crate's `verify` uses `subtle::ConstantTimeEq`
internally; the `argon2` and `scrypt` crates' `PasswordHash::verify_password`
implementations use constant-time comparison from the `password-hash` trait.

## Dependencies

- `dreamvm-term` (path dep) -- `Term`, `Repr`.
- `dreamvm-error` (path dep) -- `Exception`.
- `dreamvm-bif-traits` (path dep) -- `BifRef`, `BifResolver`.
- `argon2` (`"0.5"`) -- Argon2id PHC-string hash + verify.
- `scrypt` (`"0.11"`) -- scrypt PHC-string hash + verify.
- `password-hash` (`"0.5"`, `features = ["rand_core"]`) -- PHC string type,
  random salt generation. Shared trait layer for argon2 + scrypt.
- `bcrypt` (`"0.16"`) -- `$2b$` hash + verify; standalone (no password-hash dep).

## Known deviations from OTP

None. Password hashing is not an OTP-native surface (it is provided entirely
by community NIFs). DREAM's output format is the standard PHC / `$2b$` format
that the community NIFs produce; there is no OTP reference implementation to
diverge from.

## Out of scope

### Out of domain

- **PBKDF2.** Already backed by `crypto:pbkdf2_hmac/5` in `dreamvm-bif-crypto`
  via the `mac` BIF surface. `:pbkdf2_elixir` is pure Elixir over
  `:crypto:mac/4`; it requires no NIF and already works on DREAM.

### Deferred (with engineering reasons)

- **Argon2d / Argon2i variants.** Engineering reason: no community library
  targets them for general password hashing. Argon2id is the recommended
  variant. Promote when a consumer requires a specific variant.
- **`#[bif]` dispatch registration in this crate.** Engineering reason: MFA
  interception wires directly to the `dreamvm-interp` dispatch intercept list,
  not through a standard `BifTable`. The primitives are `pub` for direct
  consumption by the intercept shim. A full `BifTable` in this crate would
  register MFAs that no `BifResolver` currently looks up. Revisit if a
  non-interp consumer appears.
- **Bcrypt hash migration from `$2a$` to `$2b$`.** `verify_bcrypt` accepts
  both; `hash_bcrypt` always produces `$2b$`. Migration of legacy `$2a$`
  hashes is a concern for the application layer, not the VM.
