# dreamvm-bif-password

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

This crate lets the standard `bcrypt_elixir` and `argon2_elixir` wrappers run
without a C NIF. DREAM loads their Elixir modules normally, then replaces only
the small native kernel behind these functions:

- `Elixir.Bcrypt.Base:gensalt_nif/3`, `hash_nif/2`, and `checkpass_nif/2`
- `Elixir.Argon2.Base:hash_nif/10`, `verify_nif/3`, `error_nif/1`, and
  `encodedlen_nif/6`

The rest of each package remains ordinary Elixir bytecode. Option handling,
salt generation, and Comeonin integration therefore stay with the upstream
libraries instead of being duplicated here.

The crate also exposes synchronous Rust functions for Argon2id, bcrypt, and
scrypt. Scrypt is a Rust API only; DREAM does not claim or invent a
BEAM-package NIF contract for it.

## Layer and dependencies

The password algorithms are pure computation, but their BEAM adapters use the
runtime's neutral native-trap seam so expensive work does not occupy a BEAM
scheduler. The crate depends on:

- `dreamvm-term` (layer 4) for BEAM terms
- `dreamvm-error`, `dreamvm-bif-traits`, and `dreamvm-resources` (layer 5)
- `dreamvm-bif-macro` for the `#[bif]` registrations
- `argon2`, `bcrypt`, `scrypt`, and `password-hash` for the algorithms

It performs no I/O other than the entropy used by the direct Rust hashing
helpers when they generate a salt.

## Compatibility contract

The intercepted surface is pinned to `bcrypt_elixir` 3.3.2 and
`argon2_elixir` 4.1.3. Its argument types, return shapes, and error codes come
from the packages' Elixir stubs and C sources, not from a DREAM-specific API.

### bcrypt_elixir 3.3.2

- `gensalt_nif/3` accepts a 16-byte binary salt, an unsigned cost, and the
  integer value of `$a` or `$b`. It returns the 29-byte bcrypt salt binary.
- `hash_nif/2` accepts LATIN-1 charlists for the password and salt and returns
  the 60-byte hash binary.
- `checkpass_nif/2` accepts LATIN-1 charlists and returns `0` for a match or
  `-1` otherwise.

The package checks `enif_get_string` in a way that treats its negative
"buffer too small" result as success. DREAM therefore preserves the resulting
truncation to 255 password bytes, 29 salt bytes, and 60 stored-hash bytes.
Valid values with trailing bytes are accepted after truncation. This is odd,
but changing it to the more intuitive `badarg` would break the executable
package contract.

### argon2_elixir 4.1.3

- `hash_nif/10` accepts the package's time, memory-exponent, parallelism,
  password, salt, format, hash-length, encoded-length, type, and version
  values. It returns `{RawHex, Encoded}` as charlists or a reference error
  code. Types `0`, `1`, and `2` select Argon2d, Argon2i, and Argon2id.
- `verify_nif/3` returns `0` for a match, `-35` for a mismatch, and the
  corresponding reference error for malformed input. The explicit type must
  agree with the PHC identifier; an invalid type returns `-26`.
- `error_nif/1` turns a reference error code into a charlist.
- `encodedlen_nif/6` includes the trailing C NUL in the required buffer size,
  just like `argon2_encodedlen`.

Argon2 verification has the same fixed-buffer behavior: encoded charlists are
truncated to 1023 bytes before parsing. Invalid list structure still raises
`badarg`; malformed or truncated PHC content returns the reference decoding
code.

The Argon2 hash path computes the KDF once. It uses that raw output both for
the optional hexadecimal result and for the PHC value, avoiding a second
`hash_password` call.

## Rust API

The direct functions are ordinary synchronous Rust calls:

- `hash_argon2id` and `verify_argon2id`
- `hash_bcrypt` and `verify_bcrypt`
- `hash_scrypt` and `verify_scrypt`

They return `PasswordError` for invalid hashes, invalid parameters, or failed
computation. Callers that use these functions directly choose their own
threading policy. Verification uses the constant-time comparison supplied by
the underlying crates.

## BEAM scheduling

The package-facing functions follow the scheduling flags in the original NIFs:

- bcrypt `hash_nif/2` and `checkpass_nif/2` run as blocking native traps;
- Argon2 `hash_nif/10` and `verify_nif/3` run as blocking native traps;
- salt formatting, encoded-length calculation, and error-message lookup remain
  synchronous because they do not perform password work.

Inputs are copied into owned Rust values before the worker handoff. The worker
publishes owned output, and the parked process builds BEAM terms only when it
resumes with its region installed. Dropping the process's pending trap cancels
queued work and discards output from a calculation that was already running.
The underlying password calls are not interruptible mid-KDF, so cancellation is
checked immediately before and after each call. Argon2 output and memory-block
buffers are reserved fallibly before initialization; allocation failure returns
the package's `-22` error rather than entering an infallible allocation path.

Tokio blocking submissions have a per-VM admission bound. The no-runtime
fallback has a fixed worker set and bounded queue. Either path reports
`error:system_limit` when it cannot admit more work; it never falls back to
running a hash on a scheduler thread.

Direct off-slot calls, used by focused Rust tests and native re-entry, stay
synchronous. The neutral trap helper asserts that this fallback is not reached
while a scheduler VM state is installed without its required pid attribution.

## Dispatch and module loading

The default BIF registry is merged into the aggregate table by
`dreamvm::build_bif_table`. Under `term-heap-kernel-migration`, the owning
`BifFn` table and generated `[Term]` shims are absent; selected stateless
registration comes only from lexical `dreamvm-bif-traits` inventory.
Converting the package-facing bodies to that authority is separate body work.
The wrapper-module routing constant remains available in both compositions.
`dreamvm-interp::try_intercept_password_nif` handles external and `apply`
calls, while IR lowering replaces local calls to a registered NIF stub.
Unrecognised functions in the wrapper modules continue to run as bytecode.

Both packages use `@on_load` and reject a failed `erlang:load_nif/2` call.
DREAM therefore returns `ok` for the `bcrypt_nif` and `argon2_nif` basenames:
the compatible Rust kernel is already available. Other NIF libraries still
receive `{error, {load, not_supported}}`.

## Tests

- Unit tests cover the Rust primitives, published known-answer vectors, exact
  term marshalling, and the package-facing return shapes.
- `tests/nif_dispatch_round_trip.rs` exercises the aggregate BIF dispatch path
  and cross-implementation credential round trips.
- `crates/dreamvm/tests/password_fairness.rs` loads real `.beam` fixtures. It
  compares fixed bytes, outputs, and errors captured from the pinned Hex
  packages, proves a separate BEAM ticker advances during all four expensive
  operations, and checks that killing a hashing process does not deliver the
  completed worker result.

## Intentional differences

For Argon2's encoded-output form, the C NIF leaves the tuple's unused raw-hash
buffer uninitialised and the Elixir wrapper discards it. DREAM returns `[]` in
that position. The raw-output form returns the same lowercase hexadecimal
value as the package.

An `encodedlen` of zero asks the C NIF not to encode, after which it exposes an
uninitialised buffer as a string. The package wrapper does not use that value.
DREAM returns `[]` for the encoded element, giving the raw-output form a stable
and memory-safe result.

The C Argon2 implementation accepts any `u32` version and includes that raw
integer in its initial hash. RustCrypto 0.5 exposes only versions 16 and 19.
DREAM matches those versions, including the wrapper's normal version 19 path,
and loudly returns `-26` for other direct-MFA version values. The follow-up is
tracked in `docs/process/backlog.md`; this narrow direct-stub edge is not
described as fully compatible.

PBKDF2 is not part of this crate. `pbkdf2_elixir` is pure Elixir over
`:crypto`, and its required HMAC/PBKDF2 operations belong to
`dreamvm-bif-crypto`.
