# dreamvm-bif-password

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-password` backs the native NIF leaves of `bcrypt_elixir` and
`argon2_elixir` in pure safe Rust on `dreamvm-core-bif` (`src/core_bifs.rs`),
allowing Elixir applications to run standard Comeonin password hashing without
loading C NIF shared objects:

- `Elixir.Bcrypt.Base:gensalt_nif/3`, `hash_nif/2`, and `checkpass_nif/2`
- `Elixir.Argon2.Base:hash_nif/10`, `verify_nif/3`, `error_nif/1`, and
  `encodedlen_nif/6`

Option handling, salt generation, and higher-level wrapper APIs remain ordinary
Elixir bytecode. `dreamvm-core-code` intercepts `@on_load` `erlang:load_nif/2`
calls for `bcrypt_nif` and `argon2_nif` so both Elixir modules commit cleanly
(ADR 0025).

The crate also exports synchronous Rust primitives (`hash_argon2id`,
`verify_argon2id`, `hash_bcrypt`, `verify_bcrypt`, `hash_scrypt`,
`verify_scrypt`, `PasswordError`). Scrypt is a Rust-only helper; no BEAM NIF
surface is registered for it. PBKDF2 belongs to
[`dreamvm-bif-crypto`](dreamvm-bif-crypto.md).

## Compatibility contract

The NIF contract is pinned to `bcrypt_elixir` 3.3.2 and `argon2_elixir` 4.1.3:

- **bcrypt_elixir**: `gensalt_nif/3` formats a 16-byte binary salt, cost, and
  `$a`/`$b` revision into a 29-byte salt binary; `hash_nif/2` and
  `checkpass_nif/2` accept Latin-1 charlists (preserving the C NIF's
  `enif_get_string` fixed-buffer truncation to 255 password bytes, 29 salt
  bytes, and 60 hash bytes) and return the 60-byte hash binary or `0`/`-1`.
- **argon2_elixir**: `hash_nif/10` supports Argon2d (`0`), Argon2i (`1`), and
  Argon2id (`2`), computing the KDF once for both raw lowercase hex and PHC
  output; `verify_nif/3` truncates encoded charlists at 1023 bytes and returns
  `0`, `-35` (mismatch), or reference Argon2 error codes; `error_nif/1` maps
  error codes to charlists; and `encodedlen_nif/6` matches `argon2_encodedlen`
  including the trailing C NUL byte.

### Intentional differences from C memory behavior

- Unused elements in `hash_nif/10`'s `{RawHex, Encoded}` tuple return `[]`
  instead of exposing uninitialized C stack bytes.
- RustCrypto `argon2` 0.5 supports Argon2 versions `0x10` (16) and `0x13` (19);
  other direct-stub version integers return `-26` (tracked in
  [`docs/process/backlog.md`](../process/backlog.md)).

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term words, region builders, and
  `CoreBifRegistration`.
- `argon2`, `bcrypt`, `scrypt`, `password-hash`, `base64`, and `inventory`.

The crate carries `#![forbid(unsafe_code)]` via workspace lints and performs no
I/O other than OS entropy when generating salts in the Rust helper API.

## Verification

- Unit tests in `argon2id.rs`, `bcrypt.rs`, `scrypt.rs`, and `nif.rs` verify
  known-answer vectors, fixed-buffer truncation, error codes, and encoded-length
  formulas.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) verify the registered `CoreBifRegistration`
  entries across interpreter and Cranelift JIT execution.

```bash
mise exec -- cargo nextest run -p dreamvm-bif-password
mise exec -- cargo test --doc -p dreamvm-bif-password
```
