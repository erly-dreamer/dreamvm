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

This crate delivers both the native computation layer and the BEAM-facing BIF
surface. The community-library NIF-stub MFAs (`Elixir.Bcrypt.Base:*`,
`Elixir.Argon2.Base:*`) are authored here as `#[bif]` functions (ADR 0003,
`src/nif.rs`) and registered in a hand-rolled `BIF_REGISTRY` / `BifTable`
(`src/dispatch.rs`, mirroring `dreamvm-bif-crypto`). The interpreter intercepts
these MFAs at the dispatch level (`dreamvm-interp::try_intercept_password_nif`,
the same pattern as `prim_file` / `init` / `code`) and routes them to the
native kernels; the pure-Elixir wrappers (`Bcrypt.Base`, `Argon2.Base`) run
unchanged, so their option handling / salt generation / encoding rides along
and only the C kernel is replaced.

### The NIF surface is pinned EMPIRICALLY (no fabricated shapes)

Every intercepted MFA, arity, argument term-type (binary vs charlist), and
return shape is taken from the real hex packages at their locked versions, by
reading the Elixir NIF-stub modules AND the C NIF source (the `ErlNifFunc`
table + `ERL_NIF_INIT` module atom + `enif_*` accessors + return
constructors). Sources read:

- **`:bcrypt_elixir` 3.3.2** -- `lib/bcrypt/base.ex` + `c_src/bcrypt_nif.c`.
  `ERL_NIF_INIT(Elixir.Bcrypt.Base, ...)`:
  - `gensalt_nif/3` `(CSalt::binary[16], LogRounds::uint, Minor::uint)`
    -> binary[29] `$2{minor}${rounds:02}${b64(csalt)}`. LogRounds clamped to
    `4..=31`; Minor is ASCII 97 (`a`) / 98 (`b`). (`enif_inspect_binary` +
    `csalt.size != 16` -> badarg.)
  - `hash_nif/2` `(Password::charlist, Salt::charlist[29])` -> binary[60]
    (full `$2b$`/`$2a$` hash). (`enif_get_string(...LATIN1)`; the wrapper
    passes `:binary.bin_to_list/1`.)
  - `checkpass_nif/2` `(Password::charlist, StoredHash::charlist)` -> int
    (`0` match, `-1` mismatch).
- **`:argon2_elixir` 4.1.3** -- `lib/argon2/base.ex` + `c_src/argon2_nif.c`.
  `ERL_NIF_INIT(Elixir.Argon2.Base, ...)`:
  - `hash_nif/10` `(TCost, M, Parallelism, Password::binary, Salt::binary,`
    `Raw, HashLen, EncodedLen, Type, Version)` -> `{HashHex::charlist,`
    `Encoded::charlist}` on success or an int error code. `m_cost = 1 << M`;
    Type 0/1/2 = Argon2d/i/id; Version 0 -> `ARGON2_VERSION_NUMBER` (0x13).
    `Raw` truthy -> first element is lowercase-hex of the raw hash (the
    wrapper's `handle_result` selects `{_, encoded}` for format 0,
    `{raw, _}` for format 1). (`enif_inspect_binary` on Password+Salt.)
  - `verify_nif/3` `(StoredHash::charlist, Password::binary, Type::uint)`
    -> int (`0` match, `-35` = `ARGON2_VERIFY_MISMATCH`, else error). Params
    parsed from the encoded StoredHash; Password is the raw binary.
  - `error_nif/1` `(ErrorCode::int)` -> charlist (message).
  - `encodedlen_nif/6` `(TCost, M, Parallelism, SaltLen, HashLen, Type)`
    -> int (encoded PHC length; `m_cost = 1 << M`).

The C-NIF citations live inline in `src/nif.rs`. A test that drove a
self-invented call shape would be the explicit anti-pattern
(`test-discipline.md`); the surface here is pinned to the bytes the wrappers
actually pass.

### `:pbkdf2_elixir` -- already works, no new code

`:pbkdf2_elixir` is **pure Elixir over `:crypto`**: `Pbkdf2.Base` runs an HMAC
loop via `:crypto.mac(:hmac, Alg, Key, Data)` and never calls
`erlang:load_nif/2`. DREAM already implements `crypto:mac/4` and
`crypto:pbkdf2_hmac/5` (`dreamvm-bif-crypto`), so the library runs unchanged on
the existing surface -- verified by reading its published source (no
`load_nif` / `nif_error`), no code added here. (`Elixir.Pbkdf2.Base` is listed
in `PASSWORD_NIF_MODULES` only so a stale build that somehow reaches a
`pbkdf2_nif` stub gets the same clear load-failure message rather than a bare
`undef`.)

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

### Primitive functions (`src/{argon2id,bcrypt,scrypt}.rs`)

Plain `pub` Rust over the RustCrypto password-hash crates, used by the BIF
layer and available for direct (non-interp) consumption:

- `hash_argon2id(password, params) -> Result<String, PasswordError>`
- `verify_argon2id(password, hash_str) -> Result<bool, PasswordError>`
- `hash_bcrypt(password, cost) -> Result<String, PasswordError>`
- `verify_bcrypt(password, hash_str) -> Result<bool, PasswordError>`
- `hash_scrypt(password, params) -> Result<String, PasswordError>`
- `verify_scrypt(password, hash_str) -> Result<bool, PasswordError>`

Verification uses constant-time comparison from the underlying RustCrypto and
`bcrypt` crate implementations.

### BIF surface (`src/nif.rs` + `src/dispatch.rs`)

The intercepted NIF-stub MFAs, authored with `#[bif]` (ADR 0003) and exported
via `BIF_REGISTRY` / `BifTable` (the same shape as `dreamvm-bif-crypto`):

- `Elixir.Bcrypt.Base:gensalt_nif/3`, `:hash_nif/2`, `:checkpass_nif/2`
- `Elixir.Argon2.Base:hash_nif/10`, `:verify_nif/3`, `:error_nif/1`,
  `:encodedlen_nif/6`

`BIF_REGISTRY` is merged into the aggregate `dreamvm-bif-erlang::BifTable` by
`dreamvm::build_bif_table`. `PASSWORD_NIF_MODULES` lists the recognised
password-NIF stub modules for the interp intercept's fail-loud branch.

## Dispatch-level NIF interception (landed)

`dreamvm-interp::try_intercept_password_nif` fires in both the call and
tail-call dispatch chains, ahead of the generic BIF-table path:

1. A **recognised** MFA (`PASSWORD_NIF_MODULES` x a registered function) is
   routed to the native kernel via the aggregate `BifTable` -- synchronous,
   never a trap (password hashing is pure CPU compute). This serves an
   EXTERNAL / `apply` call landing directly on a NIF stub.
2. A **recognised module, unrecognised function** falls through to the normal
   bytecode path (`None`), mirroring `try_intercept_os_mon`. These wrapper
   modules are not pure NIF-stub modules: `Bcrypt.Base` / `Argon2.Base` /
   `Pbkdf2.Base` also carry ordinary Elixir helpers (`gen_salt/2`,
   `hash_password/2`, `hash/3`, all of `Pbkdf2.Base`) that Comeonin reaches by
   an external `call_ext` into the same module. Those must run as bytecode --
   an earlier fail-loud branch here raised `password_nif_not_loaded` for them,
   which broke the real `:bcrypt_elixir` / `:argon2_elixir` / `:pbkdf2_elixir`
   packages outright (`Bcrypt.hash_pwd_salt` -> `Bcrypt.Base.gen_salt/2` blew up
   before any NIF stub was reached). The wrapper's own LOCAL call into the NIF
   stub (`gensalt_nif/3` etc.) is served natively by the IR lower pass: the
   Elixir stub body opens with a `nif_start` opcode, which the lowerer rewrites
   to `NifStartBifIntercept` whenever the MFA resolves to a registered BIF. A
   genuinely-unbacked stub (no registered BIF) keeps its
   `erlang:nif_error(not_loaded)` body and raises `not_loaded`, exactly as C
   BEAM does when a NIF fails to load.

### `load_nif/2` returns `ok` for these NIF libraries

`Bcrypt.Base` / `Argon2.Base` declare `@on_load {:init, 0}`, and `init/0`
**raises** on any non-`:ok` `load_nif` return (unlike `prim_tty:load/0`, they
have no `{error, {reload, _}}` arm). A raising `on_load` fails the *whole
module load* in BEAM -- which would make the stub MFAs unreachable, so the
dispatch intercept would never fire. DREAM therefore special-cases the NIF
basename in `erlang:load_nif/2` (`dreamvm-interp::dispatch_code_loading_bif`):
for `bcrypt_nif` / `argon2_nif` it returns `ok`, because DREAM ships the native
kernels -- the semantic outcome is "already loaded" (the same posture as the
`prim_tty` `{error, {reload, _}}` special case). `init/0` then returns `:ok`,
the wrapper module loads cleanly, its `:erlang.nif_error(:not_loaded)` stub
bodies stay in place, and the MFA intercept replaces them at call time. All
*other* NIF libraries still get `{error, {load, not_supported}}` (the honest
"no NIF runtime" signal). The path basename is matched (`.../priv/bcrypt_nif`
-> `bcrypt_nif`) since `:code.priv_dir/1` produces an absolute path.

## Test strategy

**Primitive KAT + round-trip** (`src/{argon2id,bcrypt,scrypt}.rs`): hash-then-
verify round-trips plus known-answer vectors against published references --
Argon2id RFC-9106/P-H-C reference vector, bcrypt `$2b$`/`$2a$` vectors from
independent implementations (OpenBSD/Python/Node/Go), scrypt RFC-7914 Section
12 vectors. The `bcrypt` crate's `verify` uses `subtle::ConstantTimeEq`; the
`argon2`/`scrypt` verifiers use the constant-time `password-hash` comparison.

**NIF-surface unit tests** (`src/nif.rs`): drive each `#[bif]` `_inner` with
the exact term types the wrappers pass (binary vs charlist), asserting the
return shapes (29-byte salt binary, 60-byte hash binary, `{HashHex, Encoded}`
tuple, `0`/`-1`/`-35` integers) and term-marshalling edge cases.

**Cross-VM round-trip integration** (`tests/nif_dispatch_round_trip.rs`):
drives the BIFs through `BifTable::dispatch` -- the exact path the interp
intercept takes -- and asserts the credential round-trip invariant both
directions: (1) a reference-produced `$2b$` / argon2id-PHC hash verifies under
DREAM's `checkpass_nif` / `verify_nif`; (2) a hash DREAM's `gensalt_nif` +
`hash_nif` / `hash_nif` produces verifies under DREAM AND under an independent
reference verifier (the `bcrypt` crate / the RustCrypto argon2 verifier through
a different entry point), proving the output is a portable, not DREAM-local,
credential. This is the cross-VM swap-survival contract.

## Dependencies

- `dreamvm-term` (path dep) -- `Term`, `Repr`, `ReprView`.
- `dreamvm-error` (path dep) -- `Exception`, `BifReturn`, `BifFn`.
- `dreamvm-bif-traits` (path dep) -- `BifRef`, `BifResolver`.
- `dreamvm-bif-macro` (path dep) -- the `#[bif]` attribute macro (ADR 0003).
- `erly-symbols` + `inventory` (workspace deps) -- required by the `#[bif]`
  macro expansion (the panic atom + `inventory::submit!` registration).
- `argon2` (`"0.5"`) -- Argon2id PHC-string hash + verify.
- `scrypt` (`"0.11"`) -- scrypt PHC-string hash + verify.
- `password-hash` (`"0.5"`, `features = ["rand_core"]`) -- PHC string type,
  random salt generation. Shared trait layer for argon2 + scrypt.
- `bcrypt` (`"0.16"`) -- `$2b$` hash + verify; standalone (no password-hash dep).
- `base64` (`"0.22"`) -- bcrypt's custom-alphabet salt codec (`bcrypt::BASE_64`)
  for `gensalt_nif`/`hash_nif` salt-string round-trip.

## Known deviations from OTP

Password hashing is not an OTP-native surface (it is provided entirely by
community NIFs); DREAM's output format is the standard PHC / `$2b$` format the
community NIFs produce, so there is no OTP reference to diverge from. Two
behavioural notes relative to the C NIFs:

- **`argon2 hash_nif` first tuple element when `Raw == 0`.** The C NIF leaves
  its `hash` buffer uninitialised for the encoded (`format 0`) path; the Elixir
  `handle_result` discards that element (`{_, encoded}`). DREAM returns an
  empty charlist (`[]`) there rather than uninitialised bytes -- deterministic
  and only observable if a caller bypasses the wrapper and inspects the
  discarded element. For the raw (`format 1`) path the element is the
  lowercase-hex of the raw hash, matching the C NIF.
- **`load_nif/2` returns `{error, {load, not_supported}}`** for these modules
  (DREAM has no C-NIF runtime). The wrappers' `@on_load` raises a descriptive
  message in their `init/0`, but the loaded stub bodies remain in place and the
  dispatch intercept replaces them. Pure-BEAM callers observe the native kernel
  behaviour unchanged.

## Out of scope

### Out of domain

- **PBKDF2.** Already backed by `crypto:pbkdf2_hmac/5` in `dreamvm-bif-crypto`
  via the `mac` BIF surface. `:pbkdf2_elixir` is pure Elixir over
  `:crypto:mac/4`; it requires no NIF and already works on DREAM.

### Deferred (with engineering reasons)

- **Argon2 hash-time variant selection on `hash_nif`.** The native kernel
  honours the `Type` arg (0/1/2 = Argon2d/i/id) when *producing* a hash. On
  `verify_nif` the variant is taken from the parsed PHC ident (the RustCrypto
  verifier dispatches on it), so the `Type` arg is advisory there -- matching
  the C NIF, which also derives params from the encoded string. No engineering
  gap: every variant verifies correctly from its own encoded string.
- **Bcrypt hash migration from `$2a$` to `$2b$`.** `verify_bcrypt` accepts
  both; `hash_bcrypt` always produces `$2b$`. Migration of legacy `$2a$`
  hashes is a concern for the application layer, not the VM.
