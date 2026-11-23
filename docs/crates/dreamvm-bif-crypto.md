# dreamvm-bif-crypto

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-crypto` implements the native NIF leaves behind OTP 29's `crypto`
and `public_key` modules on `dreamvm-core-bif` (`src/core_bifs.rs`). Loaded OTP
`crypto.beam` and `public_key.beam` run unmodified as BEAM bytecode, delegating
hashing, MACs, CSPRNG, symmetric and AEAD ciphers, PBKDF2, RSA/EC/Edwards/DH
public-key operations, post-quantum ML-KEM (FIPS 203) and ML-DSA (FIPS 204),
and X.509 certificate helpers to this crate without loading OpenSSL C NIFs.

`dreamvm-core-code` intercepts `crypto:on_load/0`'s `erlang:load_nif/2` call so
`crypto.beam` commits cleanly (ADR 0025), and VM composition roots retain all
registrations via `dreamvm_bif_crypto::core_bif_link_anchor()`.

## Surface organization

`src/core_bifs.rs` registers all `CoreBifRegistration` entries over pure
byte-slice cryptographic backends:

- **Digests, XOFs, MACs, and constant-time equality (`streaming.rs`, `mac.rs`,
  `hash_equals.rs`)**: one-shot `hash_nif/2` and immutable-value streaming
  `hash_init_nif/1`, `hash_update_nif/2`, `hash_final_nif/1`, and
  `hash_final_xof_nif/2` (`SharedColdResourceTable` handles), `mac_nif/4` and
  streaming MACs (HMAC, CMAC, Poly1305), `do_exor/2`, and `hash_equals_nif/2`.
  Over-length XOF requests on fixed-width digests are safely rejected instead of
  exposing uninitialized bytes; see
  [upstream-issues.md](../process/upstream-issues.md#otp-crypto-hash-xof-uninitialized-tail).
- **Random and KDF (`rand_selected.rs`, `pbkdf2.rs`)**:
  `strong_rand_bytes_nif/1`, `strong_rand_range_nif/1`, `rand_uniform_nif/2`,
  and `pbkdf2_hmac_nif/5` (preserving OTP's `pbkdf2_hmac.c` EEP-54 indexed
  errors).
- **Symmetric and AEAD ciphers (`cipher_selected.rs`)**: stateful `ng_crypto_*`
  streaming contexts (in-place resource mutation for block and stream modes,
  `crypto_get_data/1` with initial `-1` padding size) and one-shot block,
  stream, and AEAD (`AES-GCM`, `AES-CCM`, `SM4-GCM`, `SM4-CCM`,
  `ChaCha20-Poly1305`) operations. Hot binary inputs to `aead_cipher_nif/7`,
  `aead_cipher_nif/4`, and `ng_crypto_one_time_nif/5` borrow `&[u8]` directly
  through `TurnRead` without input `Vec<u8>` copies, resolve cipher atoms via
  thread-local caches, cache up to 4 expanded AEAD and AES-CTR key schedules per
  thread (zeroizing evicted key bytes on overwrite and drop), read immutable
  `CoreAeadRes` handles without a mutex, and encrypt/decrypt in place inside
  `HeapBin` (`<= 64 B`) or `TrackedBinVec` (`OriginAlloc<Binary>`), delegating
  iodata lists and error cases to the compat path to preserve exact OTP 29
  `error_info`. The cipher table
  matches OTP 29.0.5's exactly: there is no generic `aes_ofb` alias, and naming
  it takes OTP's `Unknown cipher` rejection.
- **Public-key and modular arithmetic (`pkey_selected.rs`,
  `rsa_crypt_selected.rs`, `generate_key.rs`, `der.rs`)**: `mod_exp_nif/4`,
  `pkey_sign_nif/5`, `pkey_verify_nif/6`, `pkey_crypt_nif/6` (PKCS#1 v1.5, OAEP
  with binary labels, PSS, X9.31 with `c-openssl`, and raw RSA over 3- and
  8-element private keys), DH, ECDH, and `eddh`/`ecdh` over `x25519` and `x448`.
- **Post-quantum cryptography (`mlkem.rs`, `mldsa.rs`)**: ML-KEM-512/768/1024
  keygen, `encapsulate_key_nif/2`, and `decapsulate_key_nif/3`; ML-DSA-44/65/87
  keygen, signing, and verification.
- **Capabilities, metadata, and PKI (`supports.rs`, `info.rs`,
  `pki_selected.rs`, `certificate_result.rs`)**: `hash_info/1`,
  `cipher_info_nif/1`, `info_fips/0` (`not_supported`), `supports` algorithm
  tables kept strictly aligned with executable backends, and
  `decode_otp_certificate_deep_etf` for deep `'OTPCertificate'` DER decoding.
- **Optional OpenSSL backend (`backend.rs`, default-off `c-openssl` feature)**:
  adds safe-wrapper `openssl` support for DSS/DSA, Ed448, RSA X9.31 signatures,
  and brainpool/binary EC curves (ADR 0026).

## Safety and current limitations

The crate enforces `unsafe_code = "forbid"` (workspace lints) in both default
and `c-openssl` builds, using `zeroize` to wipe cached key material.

Remaining parity items tracked in [`docs/process/backlog.md`](../process/backlog.md):

- SLH-DSA (`pkey_sign_heavy_nif/5`) awaits a mature safe Rust or `openssl`
  wrapper backend.
- SRP private NIF producers and optional-curve keygen/agreement remain withheld
  from `supports` until complete end-to-end producers land.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term words, region builders, cold handles, and
  `CoreBifRegistration`.
- `dreamvm-resources` (layer 5): cancellation tokens for long-running operations.
- `erly-etf` and `erly-symbols`: portable ETF terms and canonical atoms.
- `ring`, RustCrypto crates (`aes`, `cbc`, `cfb-mode`, `ctr`, `ofb`, `ecb`,
  `ccm`, `gcm`, `sm4`, `chacha20poly1305`, `des`, `blowfish`, `rc2`, `cmac`,
  `hmac`, `pbkdf2`, `hkdf`, `rsa`, `dsa`, `p256`, `p384`, `p521`, `k256`,
  `sha1`, `sha2`, `sha3`, `md-5`, `md4`, `ripemd`, `blake2`, `ml-kem`,
  `ml-dsa`), `x25519-dalek`, `ed25519-dalek`, `x448`, `x509-parser`,
  `num-bigint`, `num-traits`, `rand`, `zeroize`, `inventory`, and optional
  `openssl` (`c-openssl`).

## Verification

- Pure KAT and OTP 29 differential tests in `pkey_selected_kat.rs`,
  `mlkem_kat_vectors.rs`, `mldsa_kat_vectors.rs`, `cipher_selected.rs`,
  `streaming.rs`,
  and `tests/pki_deep_certificate_diff.rs`.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) and CLI `crypto`/`public_key`/`ssl` suites.

```bash
mise exec -- cargo nextest run -p dreamvm-bif-crypto
mise exec -- cargo clippy --no-deps -p dreamvm-bif-crypto --features c-openssl --all-targets -- -D warnings
```
