# dreamvm-bif-crypto

Status: ready
Milestone: v0.6 (extended surface: cipher, AEAD, public-key, supports,
  generate_key, exor, pbkdf2, ML-KEM, :public_key); v0.4 (A2) shipped the hash /
  MAC / streaming-hash / CSPRNG base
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
canonical -- and only -- SHA-1 atom in OTP is `sha`
(`lib/crypto/src/crypto.erl:704`: `-type sha1() :: sha.`). DREAM matches:
the public crypto BIF surface accepts `sha` and **rejects the atom `sha1`
with `error:badarg`** everywhere OTP does (`hash/2`, `hash_init/1`,
`mac(hmac, ...)`, `sign/verify` DigestType, OAEP `rsa_oaep_md`), and
`crypto:supports(hashs)` does not list `sha1`. DREAM formerly accepted
`sha1` as an "intentional alias" -- that was a BEAM-compat divergence, not
an additive extension (it changed the observable result on an input OTP
rejects), and is now removed. Probed live against OTP 29.0.1:
`crypto:hash(sha1, _)` => `error:{badarg,{"hash.c",111},...}`,
`crypto:mac(hmac, sha1, _, _)` => `error:{badarg,{"mac.c",281},...}`,
`crypto:hash_init(sha1)` => `error:{badarg,{"hash.c",175},...}`,
`crypto:sign(rsa|ecdsa, sha1, _, _)` => `error:{badarg,{"pkey.c",278},...}`.
The internal PBES2 PKCS#8 path (`pki.rs`) still uses the string `"sha1"`
as the RFC-8018 default PRF, but it feeds only the lower-level
`pbkdf2::pbkdf2_hmac` helper (which keeps that internal alias); it never
reaches the public BIF surface.

### `crypto:on_load/0` must commit (the `load_nif/2` "already loaded" case)

OTP's `crypto:on_load/0` (`lib/crypto/src/crypto.erl`) loads its NIF via
`erlang:load_nif(filename:join([code:priv_dir(crypto), "lib", "crypto"]), _)`
and **returns the load result as the on_load value**. DREAM ships native
`crypto` BIFs (this crate) and has no C-NIF ABI, so the `load_nif/2` intercept
in `dreamvm-interp`
(`dispatch::runtime_code_loading::dispatch_code_loading_bif`) must report `ok`
("already loaded") for the `crypto` library -- the same precedent as
`bcrypt_nif` / `argon2_nif` (see `dreamvm-bif-password.md`).

Why it matters: if the intercept answered `{error, {load, not_supported}}`,
`crypto:on_load/0` would return non-`ok`, which DREAM's loader treats as
`OnLoadOutcome::Fail` and **rolls the `crypto` module back** (OTP `Keep =
false`). The module then flips in and out of a loaded state: the native
`crypto:*` BIFs still answer at the MFA-dispatch level, but any call that
briefly raced the rollback saw an unloaded `crypto`. This surfaced as an
intermittent `ssh` handshake failure -- a kex computation produced wrong
cipher/MAC bytes and the OTP peer reported a strict-kex sequence violation
(`send_sequence = 1  recv_sequence = 2` / "Bad packet: Couldn't decrypt"),
independent of the kex algorithm (curve25519 and mlkem768x25519 alike). The
`ok` special-case lets `crypto:on_load/0` commit, so the module stays
deterministically loaded. Regression cover: `dreamvm-interp`'s
`crypto_nif_load_path_is_classified_already_loaded`; integration gate:
`dreamvm-cli`'s `dream_ssh_client_otp_daemon` (still `#[ignore]`d for the
separate reader-starvation timeout, but the strict-kex class is closed).

### ADR 0003 disposition (hand-rolled dispatch)

This crate uses the same hand-rolled `BifFn`/`BifEntry`/shim dispatch pattern
as `dreamvm-bif-lists` and `dreamvm-bif-maps`. A full `#[bif]` macro rewrite
is deferred to a v0.6 cleanup sweep; the hand-rolled dispatch is correct and
sufficient.

### ErasedResource::as_any (shipped at A2)

`as_any(&self) -> &dyn Any` was added to `ErasedResource` in `dreamvm-term`
to enable typed downcast from `ResourceRef` in `hash_update`/`hash_final`
(OTP analog: `enif_get_resource` in `erl_nif.c`).

## Scope -- base surface (v0.4 A2)

This section describes the original v0.4 A2 hash / MAC / streaming-hash / CSPRNG
base. The v0.6 extended surface (cipher, AEAD, public-key, `supports`,
`generate_key`, `exor`, `pbkdf2`, and the `:public_key` BIFs) is documented in
the sections below and supersedes the "deferred / notsup" notes here where it
implements an algorithm.

- `crypto:hash/2` -- one-shot hash. Algorithms: `sha` (SHA-1; the atom
  `sha1` is rejected with `badarg`, matching OTP), `sha224`,
  `sha256`, `sha384`, `sha512`, `sha512_224`, `sha512_256`, `sha3_224`,
  `sha3_256`, `sha3_384`, `sha3_512`, `ripemd160`, `sm3`, `md5`,
  `blake2b`, `blake2s` (the last two added in v0.6; see below).
  `shake128`/`shake256` return `notsup` (use `hash_xof/3`).
  `badarg` on non-binary data and on `sha1`; `notsup` on unknown algorithm.

- `crypto:hash_xof/3` -- extendable-output function hash. Algorithms:
  `shake128`, `shake256`. `OutputLength` is in bits (OTP semantics; verified
  against OTP 29.0.1: `byte_size(hash_xof(shake128, Data, N)) == N div 8`).
  `badarg` on non-binary data or non-integer length; `notsup` on non-XOF algo.
  OTP source: `lib/crypto/src/crypto.erl:hash_xof/3`.

- `crypto:mac/4` -- HMAC authentication code. `crypto:mac(hmac, Hash, Key, Data)`.
  Supported hash sub-types: same set as `crypto:hash/2` (excluding SHAKE).
  `cmac` and `poly1305` mac types were added in v0.6 (see the MAC additions
  section below). OTP source: `lib/crypto/src/crypto.erl:mac/4`.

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

- Differential oracle (ADR 0008): the committed `crypto_oracle.toml` holds
  deterministic known-answer entries for `hash/2`, `hash_xof/3`, and `mac/4`,
  verified against OTP 29.0.1. The remaining BIFs (cipher, AEAD, public-key,
  `exor`, `pbkdf2`, `generate_key`, `supports`) are covered by known-answer /
  round-trip integration tests rather than the value-comparison oracle; see
  `## Test strategy` for the rationale and the residual oracle gap.

## v0.6 extended surface (landed)

### Hash additions

- **`crypto:hash/2`** now supports `blake2b` (Blake2b-512, 64-byte output) and
  `blake2s` (Blake2s-256, 32-byte output). OTP 22+; `-type blake2() :: blake2b | blake2s`.
  Backend: `blake2` 0.10 crate. Oracle entries added and verified against OTP 29.0.1.

### Streaming XOF (hash_final_xof/2)

- **`crypto:hash_final_xof/2`** -- finalize a SHAKE128/SHAKE256 streaming state
  initialized via `hash_init(shake128|shake256)`. Length is in bits (OTP semantics;
  `len>>3` bytes produced). Calling on a fixed-length state raises `error:badarg`.
  `hash_init/1` now accepts `shake128`/`shake256` (creates XOF state). `hash_final/1`
  raises `error:badarg` on XOF states. OTP source: `lib/crypto/src/crypto.erl:hash_final_xof/2`.

### MAC additions

- **`crypto:mac/4` with `cmac`**: AES-CMAC per RFC 4493. SubType: `aes_128_cbc`,
  `aes_192_cbc`, `aes_256_cbc`, `aes_cbc` (key-length-dispatch). Backend: `cmac` 0.7.
- **`crypto:mac/4` with `poly1305`**: Poly1305 MAC (RFC 8439). SubType: `undefined`.
  Key: 32 bytes. Backend: `poly1305` 0.9.
- **`crypto:mac(hmac, ...)` covers the FULL `crypto:hash/2` digest set**
  (excluding the SHAKE XOFs), including `blake2b`, `blake2s`, and `md4` -- the
  algorithms `crypto:supports(hashs)` advertises. OTP 29.0.1 accepts all three
  as HMAC hash sub-types (probed live); an earlier DREAM version raised `notsup`
  for blake2b/blake2s/md4 -- a claimed-but-broken divergence, since a caller
  using `supports(hashs)` as a capability gate would crash where OTP succeeds.
  Now fixed and KAT-pinned (`tests/mac_oracle.rs::hmac_blake2_and_md4_match_otp`).
  The blake2 digests use a lazy-buffered RustCrypto core the `hmac` crate cannot
  wrap, so HMAC-BLAKE2 is computed via a direct RFC 2104 construction
  (`mac.rs::hmac_rfc2104`) over the EVP block sizes (128 for blake2b, 64 for
  blake2s) -- byte-for-byte with OpenSSL/OTP. `pbkdf2_hmac/5` does NOT share this
  digest set -- see its eligibility note below.

### `crypto:pbkdf2_hmac/5` digest eligibility + binary-only args

PBKDF2 output is byte-defined (PKCS#5 v2.1 / RFC 8018), and DREAM's derivation
is byte-for-byte with OTP for the eligible digests -- KAT-pinned across the SHA-1
+ SHA-2 family plus the RFC 6070 / RFC 7914 vectors in `tests/pbkdf2_oracle.rs`.
Two BEAM-compat contracts that differ from the rest of the crypto surface:

- **Digest eligibility is narrower than `hash/2`/`mac/4`.** OTP's
  `pbkdf2_hmac` NIF gates the digest on the `PBKDF2_ELIGIBLE_DIGEST` flag
  (`c_src/digest.c`), set on EXACTLY `sha, sha224, sha256, sha384, sha512,
  sha512_224, sha512_256` -- the SHA-1 + SHA-2 family. Every other digest
  (`sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`, `blake2b`, `blake2s`, the SHAKE
  XOFs) raises `error:badarg` "Not eligible digest type", and the `sha1` *alias*
  ALSO raises `badarg` (the C digest decoder registers only the atom `sha`).
  Probed live against OTP 29.0.1. An earlier DREAM version derived a key for the
  full HMAC digest set -- a claimed-but-wrong KDF (a `Plug.Crypto.KeyGenerator`
  caller would get a key from DREAM where OTP crashes); the cross-VM contract
  demands DREAM reject the same inputs. Now restricted to OTP's eligible set,
  raising `badarg` (NOT `notsup` -- `pbkdf2_hmac` has no `notsup` path).
  The internal PBES2 caller (`pki.rs`) is unaffected: its PRF set is the SHA-1 +
  SHA-2 family, and it calls the lower-level helper which still accepts the
  `sha1` RFC-8018 default-PRF alias (the public BIF body is the only place that
  enforces OTP's external eligibility contract).
- **Pass and Salt must be actual `binary()`.** Unlike `mac/4` (whose Erlang
  wrapper `iolist_to_binary`s the key), the `pbkdf2_hmac/5` Erlang wrapper passes
  Pass/Salt straight to the NIF, which `enif_inspect_binary`s them -- so a
  charlist / iolist raises `error:badarg` "Not binary" (empty binary is fine).
  DREAM previously flattened iodata here; now it requires a binary, matching OTP.
  Validation order matches OTP: digest -> Pass -> Salt -> Iter (>0) -> KeyLen (>0).

### Constant-time compare

- **`crypto:hash_equals/2`** (OTP 25+) -- constant-time comparison of two
  **equal-length** binaries. Both arguments must be `binary()` (NOT iodata --
  a list is not flattened, it raises `error:badarg`). A size mismatch raises
  `error:badarg` (it does not return `false`). Equal contents -> `true`, else
  `false`. The compare is the volatile-accumulator XOR-fold (same shape as
  OpenSSL's `CRYPTO_memcmp`): no data-dependent branch or early exit, runs the
  full length, and only over equal-length inputs (length check first, as in
  OTP). `Plug.Crypto.MessageVerifier` / `Phoenix.Token` verify a recomputed
  HMAC against a user-supplied token with this. OTP source:
  `lib/crypto/c_src/hash_equals.c:hash_equals_nif`.

### Streaming cipher API (OTP 22+)

- **`crypto:crypto_init/3`** -- initialize cipher state, no IV.
- **`crypto:crypto_init/4`** -- initialize cipher state with IV and FlagOrOptions.
  `FlagOrOptions`: `true`/`false` atom or `[{encrypt, bool} | ...]` proplist.
- **`crypto:crypto_update/2`** -- feed data; mutates state in-place (OTP semantics).
- **`crypto:crypto_final/1`** -- flush final bytes (no-padding path: returns `<<>>`).
- **`crypto:crypto_one_time/4`** -- one-shot cipher without IV.
- **`crypto:crypto_one_time/5`** -- one-shot cipher with IV.

  Supported ciphers: `aes_128_cbc`, `aes_192_cbc`, `aes_256_cbc` (and alias `aes_cbc`);
  `aes_128_ctr`, `aes_192_ctr`, `aes_256_ctr` (and alias `aes_ctr`);
  `aes_128_ecb`, `aes_192_ecb`, `aes_256_ecb` (and alias `aes_ecb`);
  `chacha20`; and `des_ede3_cbc` (alias `des3_cbc`).

  - **`des_ede3_cbc`** is 3-key Triple-DES in CBC mode (24-byte key, 8-byte IV,
    8-byte block). It is wired specifically because `beam_lib` encrypts and
    decrypts `debug_info` with it: `compile:file(_, [{debug_info_key, {des3_cbc,
    Key}}])` encrypts via `crypto:crypto_one_time(des_ede3_cbc, ...)` and
    `beam_lib:chunks(_, [debug_info])` decrypts via the same MFA
    (`lib/stdlib/src/beam_lib.erl` `decrypt_chunk/5`, `lib/compiler/src/compile.erl`
    `encrypt_debug_info/3`). Without it the encrypted-debug-info path returned
    `notsup`/`error` instead of OTP's `{ok, Mod, Bin}`. Backend: `des` 0.8
    (cipher 0.4 ecosystem); the CBC chaining is a hand-rolled 8-byte loop
    mirroring AES-CBC (the `cbc` mode crate is on cipher 0.5, incompatible with
    the 0.4 aes/ctr/des stack). KAT-pinned against OTP 29.0.1 in
    `tests/cipher_oracle.rs`; the end-to-end beam_lib round trip is covered by
    `crates/dreamvm/tests/beam_lib_encrypted_debug_info_probe.rs`.

  - **ECB** (`aes_*_ecb`) is the /4 form (no IV): each 16-byte block is
    enciphered independently, no chaining, no padding. A non-block-aligned input
    returns the **block-aligned prefix** and drops the trailing partial block
    (OTP's no-padding EVP semantics -- `<<>>` for a sub-block input), NOT
    `error:badarg`. KAT-pinned against OTP 29.0.1 for all three key sizes plus
    the `aes_ecb` key-length alias; the unaligned stance is pinned in
    `tests/aes_unaligned_oracle.rs`.
  - **`chacha20`** is the standalone ChaCha20 stream cipher (RFC 8439 / OpenSSL
    `EVP_chacha20`). The 16-byte IV is laid out exactly as OpenSSL expects: the
    first 4 bytes are the initial block counter (little-endian) and the
    remaining 12 bytes are the nonce. Any-length input (stream cipher).
    Backend: `chacha20` 0.9. KAT-pinned byte-for-byte against OTP 29.0.1,
    including a non-zero initial counter and a multi-block (>64 byte) keystream.

### Streaming `crypto_update/2` partial-block buffering (block modes)

The block modes (AES-CBC/ECB, 3DES-CBC, and the legacy DES/Blowfish/RC2/SM4
CBC/ECB families) buffer a sub-block remainder **across** `crypto_update/2`
calls, matching OpenSSL's `EVP_CipherUpdate` (which OTP's `ng_crypto_update`
drives, `lib/crypto/c_src/api_ng.c:409-497`): a partial block is held on the
cipher state and prepended to the next update, so each call emits only whole
blocks and a stream split on non-block boundaries produces the same bytes as a
single `crypto_one_time` over the concatenation. Probed live vs OTP 29.0.1
(`crypto_update(CbcState, <<"abc">>)` = `<<>>`, then a 13-byte update emits the
completed 16-byte block; chunked iolist byte-equals one-shot for every block
mode, both encrypt and decrypt). Before this, DREAM's block-mode states dropped
the cross-update partial block (a `chunks_exact` loop with no buffer), so a
misaligned split diverged.

The fix is one cross-cutting residual buffer on the streaming resource
(`cipher.rs`: `StreamState { inner, residual }`; `CipherStateInner::
residual_block_size()` returns `Some(bs)` for the block modes and `None` for the
stream modes, which carry a byte offset and buffer nothing) -- not a per-cipher
change. `crypto_final/1` on a state holding a dangling partial block drops it
and returns `<<>>` (no-padding: OpenSSL discards the remainder). `crypto_one_time`
is a single call and is unchanged -- it emits the block-aligned prefix and drops
any sub-block tail. Pinned in `tests/crypto_update_buffer.rs`
(chunked == one-shot across sub-block / aligned / multi-block-plus-tail /
byte-at-a-time / empty-first splits, all block modes, both directions; plus a
stream-mode guard that buffering does not intercept CTR/CFB/OFB/ChaCha20/RC4).

### AEAD one-shot

- **`crypto:crypto_one_time_aead/6`** -- `(Cipher, Key, IV, InText, AAD, EncFlag)`.
  EncFlag=true returns `{CipherText, Tag}`. EncFlag=false decrypts with default
  tag length.
- **`crypto:crypto_one_time_aead/7`** -- `(Cipher, Key, IV, InText, AAD, TagOrLen, EncFlag)`.

  Supported AEAD ciphers: `aes_128_gcm`, `aes_192_gcm`, `aes_256_gcm` (and `aes_gcm`),
  `chacha20_poly1305`. Backend: `aes-gcm` 0.10, `chacha20poly1305` 0.10.

  **AEAD decrypt failure returns the atom `error` as a value, NOT an
  exception.** OTP 29.0.1's `crypto_one_time_aead/7` spec is
  `DecryptResult :: OutPlainText | error` (`lib/crypto/src/crypto.erl:1817`); a
  tag mismatch evaluates to the bare atom `error`. Probed live against OTP
  29.0.1 (GCM and ChaCha20-Poly1305, both right-length-wrong tag and short tag,
  all -> `error`). An earlier DREAM version *raised* `error:decrypt_error` here
  -- a BEAM-compat divergence (pure-BEAM code matches `case ... of error ->
  ...`), now fixed. Pinned in `tests/cipher_oracle.rs` and `tests/oracle.rs`.

#### AEAD routing: `ring` fast path, RustCrypto tail

`crypto_one_time_aead` routes the **mainline AES-GCM shape** through
`ring::aead` (BoringSSL asm, the same class as OTP's OpenSSL) and keeps the
exotic tail on the pure-Rust `gcm_op_raw` path. The split (`cipher.rs`
`ring_gcm_op`):

| shape                                            | backend           | why |
|--------------------------------------------------|-------------------|-----|
| `aes_128_gcm` / `aes_256_gcm`, 96-bit IV, 16-byte tag | `ring::aead`  | the common case; `ring` exposes `AES_128_GCM`/`AES_256_GCM` with a fixed 12-byte nonce + 16-byte tag |
| `aes_192_gcm` (any)                              | `aes-gcm` 0.10    | `ring::aead` exposes no AES-192-GCM |
| non-96-bit IV (any GCM cipher)                   | `aes-gcm` 0.10    | needs the manual GHASH J0 derivation (NIST SP 800-38D S 7.1); `ring`'s `Nonce` is fixed at 12 bytes |
| truncated tag (`< 16` bytes)                     | `aes-gcm` 0.10    | `ring`'s GCM tag is fixed at 16 bytes |
| `chacha20_poly1305`, `aes_*_ccm`                 | RustCrypto        | left as-is (ChaCha20-Poly1305 is a lane candidate -- see below) |

**Why:** the AEAD surface was ~28x OTP's instruction count (perf floor run
`nif-perf-floor-2026-07-10.md`); the profile put 88% of the cost inside the
RustCrypto `aes-gcm` primitives (one-block-at-a-time autodetect dispatch,
separate CTR + GHASH passes) and only ~2.4% in DREAM glue -- a crypto-library
bulk-throughput gap, not a native-boundary gap. `ring`'s SHA path was already
at OTP parity for the same reason (BoringSSL asm), so routing the common GCM
shape through `ring` closes the gap without a new C dependency (`ring` is
already an in-tree dep) or any `unsafe` (ADR 0026's `c-openssl` covers only the
exotic-curve *correctness* tail, not this perf reroute -- no new ADR). Landed
result: the `crypto_aead` row fell from ~28x to **2.10x** OTP instructions
(`ring`'s VAES/AVX2 GCM is at parity; the 2.10x residual is the shared
native-boundary payload-copy tax -- `flatten_iodata` in-copy + `Term::binary`
out-copy -- not the crypto, a cross-cutting follow-up). Run doc:
`docs/perf/runs/crypto-aead-ring-2026-07-11.md`.

**Behaviourally invisible.** AES-GCM is deterministic, so `ring` produces
byte-identical ciphertext / tag / recovered plaintext to the RustCrypto path
and to OTP, and its constant-time tag check makes the same accept/reject
decision (tag mismatch still returns the atom `error`, not an exception). The
full boundary is differential-pinned against OTP 29.0.1 in
`tests/gcm_ring_boundary_kat.rs`: the 24-row matrix of
`{128,192,256}-gcm x {96-bit, non-96-bit IV} x {16-byte, 12-byte tag} x {AAD,
empty} x {encrypt, decrypt, corrupted-tag}` byte-matches OTP on every row, and
the existing `tests/gcm_variv_kat.rs` IV=12 vectors now exercise the `ring`
path against their committed OTP bytes.

### Public-key BIFs

- **`crypto:mod_pow/3`** -- bignum modular exponentiation. Args and result are
  `key_integer()` (integer or big-endian binary). The result is the minimal
  big-endian binary; a **zero result encodes as `<<>>`** (not `<<0>>`), and a
  **zero modulus raises `error:badarg`** (OTP/OpenSSL reject it -- not the atom
  `error`). Both probed live against OTP 29.0.1 (`mod_pow(6,2,9) =:= <<>>`,
  `mod_pow(4,13,0)` raises); an earlier DREAM version returned `<<0>>` and the
  atom `error` respectively -- both BEAM-compat divergences, now fixed and
  KAT-pinned in `tests/oneshot_sweep_oracle.rs`. Backend:
  `num-bigint::BigUint::modpow`.
- **`crypto:compute_key/4`** -- shared-secret derivation:
  - `compute_key(ecdh, OthersPublicKey, MyPrivateKey, Curve)`: `Curve` =
    `x25519` (raw 32-byte secret, RFC 7748), `secp256r1`/`prime256v1` (32-byte
    X-coordinate), `secp384r1` (48-byte X-coordinate), or `secp521r1` (66-byte
    X-coordinate). Backends: `x25519-dalek`, `p256`/`p384`/`p521` ECDH.
  - `compute_key(dh, OthersPublic, MyPrivate, [P, G])`: classic finite-field
    Diffie-Hellman, returns `OthersPublic^MyPrivate mod P` (big-endian binary).
    This is deterministic and honours `MyPrivate` in OTP (it equals
    `crypto:mod_pow/3`), so DREAM pins it byte-for-byte. It is the primitive the
    SSH (`ssh_transport`) and TLS-1.2 finite-field key exchanges drive. Backend:
    `num-bigint::BigUint::modpow`.
  - Other types/curves raise `notsup`. Byte order verified byte-for-byte against
    OTP 29.0.1 (RFC 7748 6.1 vector for x25519; fixed-key KATs for
    secp256r1/secp384r1 + DH; cross-direction round-trip for secp521r1).
    See `tests/key_agreement_oracle.rs`.
  OTP source: `lib/crypto/src/crypto.erl:compute_key/4`,
  `lib/crypto/c_src/{ec.c,dh.c}`.
- **`crypto:public_encrypt/4`** -- RSA encryption. Key = `[E, N]` (big-endian
  key_integer list). Backend: `rsa` 0.9. Padding (from the `Options` proplist):
  - `rsa_pkcs1_padding` (default) -- PKCS#1 v1.5.
  - `rsa_pkcs1_oaep_padding` -- OAEP. The OAEP digest defaults to SHA-1 (OTP's
    default: `rsa_oaep_md = NULL` -> OpenSSL SHA-1) and is overridable via
    `{rsa_oaep_md, Md}` to **any built digest** (sha, sha224, sha256, sha384,
    sha512, sha3_*, blake2b/s, md5, ripemd160, sm3); `{rsa_mgf1_md, Md}`
    overrides the MGF1 digest **independently** of the OAEP digest (defaulting to
    it); `{rsa_oaep_label, Bin}` sets the OAEP label. All cross-verified
    byte-for-byte against OTP 29.0.1 (OTP 29 links OpenSSL 3 with
    `HAVE_RSA_OAEP_MD` / `HAVE_RSA_MGF1_MD`, so it accepts any digest -- DREAM
    matches; an earlier version accepted only `sha` and silently ignored the
    label, both BEAM-compat divergences now fixed and KAT-pinned in
    `tests/oaep_padding.rs`). A **non-UTF-8** label binary raises `notsup` (the
    `rsa` crate stores the label as a `String`; ASCII labels -- the common case
    -- are exact); an **unknown** digest atom is `badarg` "Bad digest type", as
    in OTP.
  - `rsa_no_padding` -- the raw RSA primitive (`PlainText^e mod n`), no padding.
    Input must be exactly the modulus-octet length and numerically below the
    modulus (OpenSSL `RSA_NO_PADDING`); a wrong-size / out-of-range input is
    `badarg`.
  - `rsa_x931_padding` / `rsa_sslv23_padding` are not wired -- `notsup` (loud,
    never a silently mis-padded ciphertext). No DREAM consumer drives them.
- **`crypto:private_decrypt/4`** -- the inverse of `public_encrypt/4`; the same
  padding surface (PKCS#1 v1.5, OAEP with `{rsa_oaep_md, _}` / `{rsa_mgf1_md, _}`
  / `{rsa_oaep_label, _}`, and `rsa_no_padding`). Key = `[E, N, D]` or CRT form.
  Backend: `rsa` 0.9. A wrong OAEP label / digest fails closed (`badarg`).
- **`crypto:sign/4`** -- RSA PKCS1v1.5 sign (sha/sha256/sha384/sha512) and ECDSA
  sign (secp256r1+sha256, secp384r1+sha384, secp521r1+sha512; the digest is
  independent of the curve -- those are the canonical pairings). Returns
  DER-encoded signature. ECDSA keys: `[D, Curve]`. Backend: `rsa` 0.9, `p256`
  0.13, `p384` 0.13, `p521` 0.13.
  `Data` is `iodata()` (hashed with the named digest before signing) or
  `{digest, Binary}` (already-hashed: signed directly via the prehash API, with
  the digest length validated against the digest type, matching OTP's
  `get_pkey_sign_digest` / `EVP_MD_size` check). ECDSA private scalars shorter
  than the curve field width are left-padded (OTP accepts any-width
  `key_integer()` scalars), not rejected.
- **`crypto:sign/5`** -- `sign/4` plus an RSA `Options` proplist. Selects PKCS#1
  v1.5 (default) or PSS via `{rsa_padding, rsa_pkcs1_pss_padding}`. PSS MGF1 is
  the signing digest (OTP's default); salt length defaults to the digest length
  and is overridable via `{rsa_pss_saltlen, N}` (`N >= 0` explicit; `-1` and `-2`
  map to the digest length in the pinned OTP-29 OpenSSL build). For `ecdsa`,
  a non-empty option list raises `badarg` (OTP: "Only RSA supports Options").
  Backend: `rsa::pss` 0.9. OTP source: `lib/crypto/src/crypto.erl:sign/5`.
- **`crypto:verify/5`** -- RSA PKCS1v1.5, ECDSA, and EdDSA (Ed25519) verify.
  Returns `true`/`false`.
  ECDSA public keys: `[Point, Curve]`. `Data` accepts the same `iodata()` /
  `{digest, Binary}` forms as `sign/4`; a `{digest, H}` signature verifies
  against the plaintext message and vice versa (OTP invariant). The ECDSA digest
  is **independent of the curve** -- ECDSA places no constraint of its own on the
  digest, so *any* built `crypto:hash/2` digest pairs with `secp256r1` /
  `secp384r1` (probed against OTP 29.0.1: `md4`, `md5`, `ripemd160`, the `sha`
  family, `sha3_*`, `blake2b`/`blake2s`, `sm3` all hash + verify; `none` and any
  unknown atom raise `error:badarg` "Bad digest type"). The accepted set is
  exactly OTP's `hash_algorithm()` -- the ECDSA path now shares the
  `digest_fixed` helper with `crypto:hash/2` rather than carrying a narrower
  subset. See "The `crypto:verify/5` -> `pkix_path_validation/3` chain" below.
  **EdDSA (Ed25519):** `crypto:verify(eddsa, none, Msg, Sig, [PubKey, ed25519])`.
  See "EdDSA (Ed25519) sign/verify" below.
- **`crypto:verify/6`** -- `verify/5` with the RSA `Options` proplist (the
  counterpart of `sign/5`). PSS verification is strict on salt length (it honours
  the `{rsa_pss_saltlen, N}` option rather than auto-detecting). OTP-produced PSS
  signatures verify under the matching options (cross-verified KAT against OTP
  29.0.1). OTP source: `lib/crypto/src/crypto.erl:verify/6`.

### The `crypto:verify/5` -> `pkix_path_validation/3` chain

`public_key:pkix_path_validation/3` (and `public_key:pkix_verify/2`) are
pure-BEAM OTP code that ships in `public_key.beam`; DREAM runs that bytecode
directly. The **only native leaf** the chain bottoms out on is this crate's
`crypto:verify/{5,6}`. The per-certificate call, traced through the OTP source:

```
pubkey_cert:verify_signature/4          (lib/public_key/src/pubkey_cert.erl)
  -> public_key:verify/5                (lib/public_key/src/public_key.erl:1665)
    -> crypto:verify(Algorithm, DigestType, PlainText, Signature, CryptoKey, Options)
```

with, per `format_verify_key/1` and `extract_verify_data/2`:

- `Algorithm` = `rsa` | `ecdsa` | `eddsa` (Ed25519) for standard X.509 certs.
  (ML-DSA `sign`/`verify` is implemented in general -- see the ML-DSA section --
  but OTP's cert tooling does not emit ML-DSA-signed certs on this path; DSS and
  ed448 stay deferred.)
- `DigestType` = the certificate signature digest atom from `pkix_sign_types/1`
  (`sha` | `sha256` | `sha384` | `sha512`).
- `PlainText` = the encoded TBSCertificate **plaintext DER bytes** (the
  `iodata()` Msg form, *not* `{digest, _}`); `crypto:verify` hashes it with
  `DigestType`.
- `Signature` = the certificate's signature `binary()`.
- `CryptoKey` = `[E, N]` for RSA, `[Point, CurveAtom]` for ECDSA (the curve OID
  resolved to its atom name, e.g. `secp256r1`, by
  `pubkey_cert_records:namedCurves/1`).
- `Options` = `[]` for a plain cert; PSS options for an RSASSA-PSS cert.

**Critical OTP-compat invariant:** for ECDSA the `DigestType` is **independent
of the curve**. OTP/OpenSSL hash the message with whatever digest the
certificate names, then run the curve operation over the digest, truncating it
to the field bit-length per SEC1. Probed against OTP 29.0.1: every pairing in
`{sha, sha224, sha256, sha384, sha512} x {secp256r1, secp384r1, secp521r1}`
verifies. A
P-256 leaf signed under `ecdsa-with-SHA384` is routine in web PKI, so
`ecdsa_verify` must accept any supported digest for any wired curve. (DREAM
previously hard-coupled `(secp256r1, sha256)` / `(secp384r1, sha384)` and raised
`notsup` on every other pairing -- silently breaking `pkix_path_validation` at
the leaf. Fixed: the digest is now decoupled, hashed via the named digest and
fed to the curve's prehash-verify API, whose SEC1 truncation matches OTP for
over- and under-sized digests -- KAT-verified against OTP 29.0.1.)

For **secp521r1** specifically (66-byte field), a digest narrower than *half*
the field (e.g. SHA-256's 32 bytes < 33) trips RustCrypto's `bits2field` floor
and would silently fail. DREAM left-pads the prehash to the full field width
before sign/verify (`pad_prehash_to_field`), which preserves the SEC1 integer
value and matches OTP's acceptance of any digest with secp521r1. SHA-256/384
are at or above half of P-256/P-384's fields, so those arms never hit the floor.

**Error semantics (probed against OTP 29.0.1, fail-closed):** a bad / wrong /
unparseable signature verifies as `false` (never a spurious `true`); a malformed
EC public-key point (not a curve element) raises `error:badarg` ("Couldn't get
ECDSA public key", `pkey.c:703`). A wrong `true` on an invalid signature would
be a security defect; the implementation fails closed throughout.

**ECDSA error-class parity (aligned to OTP 29.0.1; `tests/ecdsa_error_parity.rs`,
covering both `sign/4` and `verify/5`):** the resolution order and class match
OTP exactly. OTP validates the digest *type* first, then the key:

1. **Digest type.** An unrecognised digest atom (`none`, the XOF atoms, or any
   unknown atom) raises `error:badarg` "Bad digest type" (`pkey.c:278`) -- ahead
   of the key check. A *built* digest (incl. `md5`) passes; `md5` then hashes and
   verifies as `false` / round-trips `true` (md5 is a real digest, not a `notsup`).
2. **`{digest, H}` length.** A pre-hashed digest whose length mismatches the
   named digest raises `error:badarg` "Bad binary size" (`pkey.c:338`) -- ahead
   of the key check.
3. **Key / curve.** A **bogus (non-curve) atom** raises `error:badarg`
   ("Couldn't get ECDSA {public,private} key", `pkey.c:511,703`): OTP cannot
   build an EC key, so the curve argument is bad. A **real ECDSA curve DREAM has
   no Rust backend for** (`secp256k1`, `secp192r1`, the brainpool/binary
   families, ...) raises `error:notsup` -- a loud, honest backend gap, never a
   silent wrong answer (`unwired_ecdsa_curve_error` keys off OTP 29.0.1's
   `crypto:supports(curves)` set narrowed to the ECDSA-capable curves). OTP would
   succeed for these wired-on-its-side curves; that divergence is the documented
   backend residual below.

This replaced an earlier blanket `notsup` for bogus curves and for md5/unknown
digests, which diverged from OTP's `badarg`. The only remaining ECDSA divergence
is the `notsup` for real curves DREAM does not back (a backend gap, not a class
bug).

**Wired ECDSA curves:** the NIST prime curves `secp256r1`/`prime256v1`
(`p256`), `secp384r1` (`p384`), `secp521r1` (`p521`), and the Koblitz curve
`secp256k1` (`k256`) -- all RustCrypto 0.13, all cross-verified against OTP
29.0.1 (`tests/ecdsa_secp521r1.rs` is the secp521r1 KAT; `tests/ecdsa_secp256k1.rs`
is the secp256k1 KAT: DREAM verifies an OTP-produced signature, re-derives OTP's
public point via `generate_key`, and reproduces OTP's ECDH shared secret via
`compute_key`). The brainpool and binary (`sect*`/`c2*`) families have no
production pure-Rust backend and stay an honest `notsup`: the RustCrypto
`bp256`/`bp384` brainpool crates carry `wip-arithmetic-do-not-use` field
arithmetic (wiring ECDSA on top of it would be worse than a loud `notsup`), and
`brainpoolP512r1` + the GF(2^m) binary curves have no crate at all. This is
`backend-impossible-in-pure-Rust`, not `no-consumer` -- promote if a maintained
brainpool/binary backend lands. The optional OpenSSL C backend (below) closes
this tail on demand.

### Optional OpenSSL C backend (`c-openssl` feature, ADR 0026)

DREAM's first C dependency, DEFAULT-OFF. Building with `--features c-openssl`
binds the `openssl` crate (OpenSSL 3.x) and closes the exotic-parity tail that
no mature pure-Rust crate reaches. The default build is unchanged: it links no
C, needs no toolchain, and every algorithm below returns the same honest
`notsup` it did before. The backend is purely additive -- it is consulted ONLY
at the `crypto:*` sites that would otherwise return `notsup` (`src/backend.rs`
is the seam; the shim compiles to `Ok(None)`/`notsup` stubs without the
feature, so the call sites in `pubkey.rs`/`generate_key.rs` carry no `cfg`).

Closed under `c-openssl`, each cross-verified against OTP 29.0.1 in
`tests/c_openssl_backend.rs` (OTP built on the same OpenSSL, so deterministic
Ed448 is byte-exact and randomized ECDSA/DSA cross-verify):

- **Brainpool ECDSA + ECDH** -- `brainpoolP256/320/384/512 r1|t1`
  (`sign`/`verify`/`generate_key`/`compute_key`). `P160/192/224` stay `notsup`:
  the `openssl` crate's `Nid` table exposes no typed constant for them.
- **Binary / characteristic-2 ECDSA + ECDH** -- the OTP `sect*`/`c2*` set.
- **Ed448** -- `sign`/`verify`/`generate_key`, byte-exact vs OTP.
- **DSS/DSA** -- `sign`/`verify`/`generate_key`. The plaintext path mirrors
  OTP's `EVP_DigestSign(md, Msg)` exactly (a raw sign-over-digest path diverges
  from OTP, so the message+named-digest EVP path is used).

`crypto:supports/*` advertises the added algorithms (`dss` + `ec_gf2m` in
`public_keys`; Ed448 + the backed brainpool/binary curves in `curves`) ONLY in
a `c-openssl` build, and never wider than what DREAM actually backs.

**Still `notsup` even with `c-openssl`: SLH-DSA (FIPS 205).** The `openssl`
crate exposes no safe SLH-DSA binding (OpenSSL 3.5+ surfaces it only via the
name-based EVP provider API). Closing it would need hand-written raw
`openssl-sys` EVP FFI, out of scope for this curated backend -- documented
parity-by-absence-of-binding, not a silent gap.

FFI posture: the `openssl` crate is a safe wrapper (its `unsafe` is internal +
audited upstream), so this crate keeps `unsafe_code = "forbid"` and writes no
`unsafe`. The necessary-FFI carve-out of ADR 0021 is satisfied behind the crate
boundary; the cost (C toolchain + libssl at build time, OpenSSL's CVE surface)
is why the feature is default-off.

**In scope here:** the `crypto:verify/{5,6}` leaf for RSA and ECDSA cert
signatures (the common Phoenix / web-PKI cases). The pure-BEAM chain logic
*above* the leaf -- name-constraint and policy processing, full
`pkix_path_validation/3` end-to-end in the VM -- is exercised by acceptance/
integration tests, not by this crate's unit tests. Residual chain gaps (e.g.
DSS/ML-DSA leaf algorithms) are routed to the backlog; EdDSA (Ed25519) and
RSASSA-PSS certs with a distinct MGF1 md are now both handled at the leaf.

`tests/pkix_chain_validation.rs` pins the multi-link leaf against a real OTP
29.0.1 three-cert chain (root -> intermediate -> leaf, ECDSA P-256/SHA-256,
fixture `tests/fixtures/pkix_chain.pem`): each link verifies `true` against its
real issuer's key, the leaf verifies **`false`** against the *root's* key (the
wrong-issuer discrimination `pkix_path_validation` builds on -- the
`{bad_cert, invalid_signature}` foundation), and a tampered TBS fails closed.
The per-link `(TBS, Sig, IssuerPoint)` triples are captured by replicating
`pubkey_cert:verify_data/1` on the OTP node.

**Scope note on the cert *decode* leg.** `pkix_path_validation` / `pkix_verify`
/ `pkix_is_issuer` / `pkix_subject_id` / `pkix_dist_points` / `pkix_normalize_name`
also need each cert ASN.1-decoded (`pkix_decode_cert(Der, otp)`). That does **not**
go through this crate's native `public_key:der_decode/2` -- it runs OTP's
generated ASN.1 module (`'OTP-PKIX':decode('OTPCertificate', Der)` ->
`pubkey_cert_records:transform`, including the deep extension decode via
`'PKIX1Implicit-2009':getdec_CertExtensions/...`) as ordinary bytecode on the
interpreter, bottoming out on `asn1rt_nif:decode_ber_tlv/1` in
`dreamvm-bif-asn1`. So the pkix chain's only native leaf in *this* crate is
`crypto:verify/{5,6}`; the cert-decode native leaf lives in `dreamvm-bif-asn1`
(B3). The native `public_key:der_decode('CRLDistributionPoints', _)` type is
unsupported here, but it is *not* on the pkix path -- pkix never calls it.

### CRL revocation surface (`der_decode('CertificateList', _)`)

The native `public_key:der_decode/2` now decodes `'CertificateList'` (CRL) into
the `#'CertificateList'{}` record byte-exact with OTP's `'PKIX1Explicit-2009'`
decoder (`pki.rs::decode_certificate_list`). This is the leaf the **whole CRL
revocation API bottoms out on**: `public_key:pkix_crl_verify/2` and
`public_key:pkix_crls_validate/3` (pure-BEAM `pubkey_crl`) both start by calling
`der_decode('CertificateList', DerCRL)`. Before it was wired, *every* CRL call
raised `error:{badarg, {unknown_type, 'CertificateList'}}` -- a BEAM-compat gap
that made the documented OTP revocation-checking path unusable on DREAM (and a
latent revocation-security gap: a caller cannot tell DREAM a cert is revoked).

The signature check does NOT re-encode the record:
`pubkey_crl:extract_crl_verify_data/2` pulls the TBS bytes from the original DER
via `'PKIX1Explicit-2009':decode_TBSCertList_exclusive/1` (asn1 bytecode +
`dreamvm-bif-asn1` leaf) and runs `crypto:verify` over them, so the only native
work this crate does is the record decode. Differential-pinned end to end in
`crates/dreamvm/tests/pkix_crl_validation_diff.rs` (DREAM runs OTP's
`public_key.beam` over a real OTP-signed CRL: correct-signer `pkix_crl_verify`
-> `true`, wrong-signer -> `false`, revoked leaf -> `{bad_cert, {revoked, _}}`,
not-revoked -> `valid`, no-CRLs -> `revocation_status_undetermined`), and the
record shape is pinned at the crate level in
`pki.rs::der_decode_certificatelist_matches_otp_record`.

**Still native-`notsup`/unwired in `der_decode/2`:** the PKCS#7 and OCSP request/
response types and `CRLDistributionPoints` (none on a CRL-validation path; the
`DistributionPoint` records used by `pkix_crls_validate` come from the cert's own
decoded extensions, not a separate `der_decode`). Promote per consumer.

### SSH ECDSA signatures (`der_decode/encode('ECDSA-Sig-Value', _)`)

`public_key:der_decode/2` and `der_encode/2` both handle `'ECDSA-Sig-Value'`
(`ECDSA-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }`,
`PKIXAlgs-2009.asn1:515`), the DER envelope an ECDSA signature's `(r, s)` pair
rides in. SSH's ecdsa host-key/user-key flow round-trips through it on both
directions: the verify path decodes the peer's signature blob
(`ssh_transport.erl:1691`, `der_decode('ECDSA-Sig-Value', Sig) -> #'ECDSA-Sig-Value'{r,s}`)
and the sign path encodes its own (`ssh_transport.erl:1719`). Before it was
wired, `ecdsa-sha2-nistp256` publickey auth failed on DREAM with
`error:{badarg, {unknown_type, 'ECDSA-Sig-Value'}}` -> an Internal-error
disconnect (the daemon could not verify the client's ecdsa signature);
`ssh-ed25519` and `ssh-rsa` were unaffected (their SSH signatures are raw blobs,
not DER). `r`/`s` are full-width curve scalars, so they decode to bignum-capable
integer Terms; a leading negative (`0x80`+) byte is `badarg` (the SSH path never
produces a negative scalar). Codec pinned byte-exact vs OTP 29.0.1 in
`pki.rs::der_{encode,decode}_ecdsa_sig_value_*`; the full publickey handshake
(all of ed25519/rsa/ecdsa) is differential-pinned end to end in
`crates/dreamvm-cli/tests/dream_ssh_pubkey_auth_diff.rs` (DREAM<->DREAM
loopback).

### SSH ed25519 host keys (Edwards PKCS#8 `PrivateKeyInfo`)

`der_decode/encode('PrivateKeyInfo', _)` (and the `'OneAsymmetricKey'` alias)
handle the Edwards-curve PKCS#8 envelope (ed25519 OID 1.3.101.112, ed448
1.3.101.113) on top of the existing rsaEncryption / id-ecPublicKey paths. For an
Edwards key the algorithm OID *is* the curve and `privateKey` is a
`CurvePrivateKey ::= OCTET STRING` wrapping the raw scalar; decode unwraps it to
`#'ECPrivateKey'{version=1, privateKey=<<raw>>, parameters={namedCurve, OID},
publicKey=asn1_NOVALUE, attributes=asn1_NOVALUE}` -- note the version is the
INTEGER `1` (OTP's `der_priv_key_decode/1` CurvePrivateKey clause), NOT the
`ecPrivkeyVer1` atom the SEC1 path yields. Encode is the exact inverse
(`OneAsymmetricKey` version 0). Before it was wired, an `ssh:daemon` given an
`ssh_host_ed25519_key` failed with `{error, "No host key available"}` (decode
raised `{badarg, {unsupported_type, 'CurvePrivateKey'}}`) and
`pem_entry_encode('PrivateKeyInfo', EdKey)` raised
`{unsupported_type, 'PrivateKeyInfo'}` -- so a node could neither load nor write
an ed25519 host key; RSA host keys were unaffected. Codec pinned byte-exact vs
OTP 29.0.1 in `pki.rs::der_{encode,decode}_private_key_info_ed25519_*`; the full
ssh forwarding + host-key surface (with an in-process-generated ed25519 host
key) is differential-pinned end to end in
`crates/dreamvm-cli/tests/dream_ssh_tunnel_hostkey_diff.rs` (DREAM<->DREAM
loopback). The generic RSA/EC `der_encode('PrivateKeyInfo', _)` record wrap is
still unimplemented (no consumer); a non-Edwards `namedCurve` is `badarg`.

### EdDSA (Ed25519) sign/verify

`crypto:sign(eddsa, none, Msg, [Priv, ed25519])` and
`crypto:verify(eddsa, none, Msg, Sig, [Pub, ed25519])` for **pure Ed25519**
(RFC 8032). Backend: `ed25519-dalek` 2.x (sharing the `curve25519-dalek`
backend already pulled by `x25519-dalek`). Verify is the security-critical
deliverable; sign is wired so DREAM-produced signatures cross-verify under OTP.

Pure Ed25519 signs the *whole message* and hashes it internally with SHA-512;
there is **no external prehash**. Consequences, all probed against OTP 29.0.1:

- `DigestType` is `none` by convention and is **ignored** (probed: `sha256`
  gives the same result as `none`). DREAM does not gate on the digest atom.
- `Msg` accepts the `iodata() | {digest, iodata()}` shape, but for Ed25519
  **both forms are the same message bytes**: `{digest, H}` is unwrapped to `H`
  and signed/verified as the whole message, with no digest-length validation
  (probed: `sign(eddsa, none, {digest,H}, ...)` == `sign(eddsa, none, H, ...)`).
  This is unlike RSA/ECDSA, where `{digest, H}` is a true prehash.
- Key shape: `[PubKey | Priv, ed25519]`. Public key is the 32-byte binary;
  private key is the 32-byte seed (what `crypto:generate_key(eddsa, ed25519)`
  returns). Signature is the 64-byte binary.

**Error semantics (probed, fail-closed):**

- valid -> `true`; tampered / wrong-key -> `false`.
- malformed *signature* (not 64 bytes / not a valid Ed25519 sig) -> `false`
  (a bad signature is a non-verifying input, never a spurious `true`). DREAM
  uses dalek's `verify_strict`, rejecting non-canonical encodings and
  small-order points (libsodium/OpenSSL-strict).
- malformed *public key* (not 32 bytes / off-curve) -> `error:badarg`
  ("Couldn't get EDDSA public key", `pkey.c:712`).
- `ed448` (and any non-`ed25519` curve) -> `error:notsup` (no Rust ed448
  backend is a workspace dependency; loud, never a silent wrong answer).

KAT-verified two ways: an OTP-29.0.1-generated keypair/signature and the
independent RFC 8032 Section 7.1 TEST 2 vector (DREAM's sign reproduces the
RFC signature byte-for-byte; Ed25519 is deterministic). Tests in
`tests/eddsa_verify.rs`. OTP source: `lib/crypto/c_src/pkey.c`
(EVP_PKEY_ED25519 sign/verify), `lib/crypto/src/crypto.erl:sign/4,verify/5`.

**Deferred:** ed448 and Ed25519ph / Ed25519ctx (the prehash/context variants).
Both raise `notsup` (loud). OTP 29 *does* drive ed448 (probed:
`crypto:sign/verify(eddsa, none, _, [_, ed448])` succeeds, 57-byte key / 114-byte
sig, `ed448` in `crypto:supports(curves)`), so it is a genuine parity gap -- but
there is no mature pure-Rust Ed448 *signature* crate to wire: `ed448-goldilocks`
0.9 exposes only the raw Goldilocks curve/decaf/ristretto arithmetic (no
`SigningKey`/`VerifyingKey`, no RFC 8032 SHAKE256 `SigEd448` scheme), and the
`ed448` 0.5 crate is only the signature *type*. Implementing Ed448 verify would
mean hand-rolling the full RFC 8032 scheme (SHAKE256 with the context prefix,
point encode/decode, cofactored verification) over raw curve primitives -- a
security-critical hand-roll that is worse than an honest `notsup` (the same
posture as the brainpool curves). Promote when a maintained pure-Rust Ed448
signature crate lands, or a consumer forces the hand-roll behind review.
Ed25519ph/ctx: no consumer (rare in certs); `ed25519-dalek` could back the
prehash variant, but OTP's `crypto` surface exposes only pure Ed25519, so there
is no parity target to match.

### ML-KEM (FIPS 203 post-quantum KEM)

`crypto:generate_key(mlkem512|mlkem768|mlkem1024, [])`,
`crypto:encapsulate_key/2` and `crypto:decapsulate_key/3`, backed by RustCrypto
`ml-kem` 0.3 (pure-Rust, audited FIPS 203). ML-KEM is security-critical -- a
hand-rolled KEM would be worse than an honest `notsup` -- so the implementation
is a thin wiring layer (`src/mlkem.rs`) over the maintained crate, exactly like
the ECDH/RSA wiring.

**API + byte layout (OTP 29.0.1).** OTP emits the raw FIPS 203 byte encodings
(no DER/PKCS#8 wrapper):

| Variant     | ek (pub) | dk (priv, expanded) | ct   | ss |
|-------------|----------|---------------------|------|----|
| `mlkem512`  | 800      | 1632                | 768  | 32 |
| `mlkem768`  | 1184     | 2400                | 1088 | 32 |
| `mlkem1024` | 1568     | 3168                | 1568 | 32 |

- `generate_key(mlkem*, [])` -> `{EncapKey, ExpandedDecapKey}`. `Params` is `[]`
  (OTP's `generate_key(Type, [], PrivKey)` clause); keygen is randomized, so the
  `PrivKeyIn` arg is ignored. The private key is the FIPS 203 *expanded* dk
  (`dk_pke || ek || H(ek) || z`), the form OTP/OpenSSL put on the wire -- NOT the
  64-byte seed. RustCrypto deprecated the expanded encoding in favour of seeds;
  DREAM uses it deliberately (with `#[allow(deprecated)]`) because OTP interop
  requires it. The embedded `ek` is byte-identical to the standalone public key.
- `encapsulate_key/2` -> `{Secret, EncapSecret}` (32-byte shared secret first,
  ciphertext second, per the OTP spec order). Randomized.
- `decapsulate_key/3` -> `Secret`. Fully deterministic including FIPS 203
  implicit rejection.

**KAT discipline (ADR 0008 differential).** `decapsulate_key/3` is the
cross-implementation anchor: it is deterministic, so a fixed `(dk, ct)` always
yields the same `ss`. `tests/mlkem_kat.rs` embeds OTP-29.0.1-generated
`(ek, dk, ct, ss)` quads for all three parameter sets and asserts DREAM's
`ml-kem` decapsulation reproduces OTP/OpenSSL's shared secret byte-for-byte --
two independent FIPS 203 implementations agreeing, not DREAM agreeing with
itself. Randomized `generate_key`/`encapsulate_key` are covered by round-trip
(`src/mlkem.rs`) plus a cross-VM test (DREAM encapsulates to OTP's pubkey, then
decapsulates with OTP's privkey). Malformed key/ciphertext material is
`error:badarg` (DREAM's crypto convention; OTP's internal OpenSSL 3-tuple error
shape is not a portable, pattern-matched value).

**Not yet wired:** the `mlkem768x25519` ssh / TLS-1.3 *hybrid* kex. The hybrid
combines an ML-KEM shared secret with an x25519 shared secret in the handshake
layer (ssh_transport / TLS key schedule), not in `crypto:*`. The pure-KEM
primitives shipped here are its building block; offering and negotiating the
hybrid kex in DREAM's ssh/ssl is a separate, larger lane (the combiner plus the
handshake plumbing). OTP source: `lib/crypto/c_src/evp.c` (EVP_PKEY ML-KEM
keygen / encapsulate / decapsulate path).

### ML-DSA (FIPS 204 post-quantum signature)

`crypto:generate_key(mldsaNN, [])`, `crypto:sign(mldsaNN, _Digest, Msg, Priv)`
and `crypto:verify(mldsaNN, _Digest, Msg, Sig, Pub)` (arities 4/5 and the
options forms 5/6) for `mldsa44` / `mldsa65` / `mldsa87`, backed by RustCrypto
`ml-dsa` 0.1.1 -- the signature sibling of the `ml-kem` crate above. It is a
stable release on the stable `signature` 3.0 stack: the same maturity bar as
the shipped ML-KEM. `src/mldsa.rs`.

- Keys/signatures are the raw FIPS 204 encodings OTP emits: the public key
  `pk`, the **expanded** secret key `sk` (not the 32-byte seed -- OTP puts the
  expanded form on the wire, as with ML-KEM; `to_expanded`/`from_expanded` are
  `#[deprecated]` upstream, used deliberately for byte-interop), and the encoded
  signature. Sizes (bytes), verified against OTP 29.0.1:
  `mldsa44` 1312/2560/2420, `mldsa65` 1952/4032/3309, `mldsa87` 2592/4896/4627.
- The `DigestType` argument is **ignored** (pure ML-DSA over the whole message,
  empty context), matching OTP -- probed live, `none`/`sha256`/`sha512` all
  produce a cross-verifying pure-ML-DSA signature. Like `eddsa`, a `{digest, H}`
  Data form is unwrapped to its inner bytes and signed as the message.
- Signing is the *deterministic* empty-context variant (RustCrypto's `SigningKey`
  Signer), so it needs no RNG and is reproducible; OTP's signer is hedged.
  Because ML-DSA signatures are therefore not byte-pinnable across the two
  implementations, the differential anchor is **cross-verification**: DREAM
  verifies OTP's real signatures, and DREAM signs under OTP's key and re-verifies
  against OTP's public key (`tests/mldsa_kat.rs`, real OTP 29.0.1 fixtures).
- Error semantics: a wrong-length key raises `badarg` (OTP "Couldn't get key");
  a wrong-length / malformed signature verifies `false` (fail-closed, never a
  spurious `true`); a non-empty `Options` list raises `badarg` ("Only RSA
  supports Options"), like `ecdsa`/`eddsa`. `from_expanded` can panic on a
  structurally-malformed (but correctly-sized) key, so the sign path contains it
  and surfaces `badarg` rather than crashing the scheduler thread.
- Advertised in `crypto:supports(public_keys)` (`mldsa44`/`mldsa65`/`mldsa87`).

The rest of the exotic-signature tail stays honest `notsup` for the #95 C
backend, because no pure-Rust crate clears the ML-DSA maturity bar: **SLH-DSA**
(`slh-dsa` is RC-only / a pre-release `signature` dep), **ed448**
(`ed448-goldilocks` is pre-release; `ed448-goldilocks-plus` is an unaudited
single-maintainer fork), the **brainpool** curves (`bp256`/`bp384` are RC and on
an incompatible elliptic-curve 0.14 stack, with no `bp512` crate at all), the
**binary** `sect*`/`c2*` GF(2^m) curves (no mature pure-Rust arithmetic), and
**DSS/DSA** (legacy; `dsa` 0.7 is stable but deferred). **Ed25519ph** is
parity-by-absence -- OTP 29's crypto surface exposes no prehashed-EdDSA path
(`ed25519ph`/`ed448ph` raise `function_clause`), so there is nothing to match.
OTP source: `lib/crypto/c_src/evp.c` (EVP_PKEY ML-DSA path).

### Supports audit

`supports/0` and `supports/1` advertise only backed algorithms:
- `hashs`: sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256, sha3_224,
  sha3_256, sha3_384, sha3_512, ripemd160, sm3, md5, md4, blake2b, blake2s. All
  backed (md4 KAT-pinned in the oracle; OTP-identical, RFC 1320).
- `macs`: hmac, cmac, poly1305. All backed.
- `ciphers`: the wired set -- AES-CBC/CTR/ECB/CFB8/CFB128/OFB (each in
  128/192/256 plus the key-length aliases), the standalone `chacha20` stream
  cipher, `rc4`, AES-GCM, AES-CCM, ChaCha20-Poly1305, `des_ede3_cbc`, and the
  legacy block ciphers (single-DES `des_{cbc,ecb,cfb}`, `des_ede3_cfb`,
  `blowfish_{cbc,ecb,cfb64,ofb64}`, `rc2_cbc`, `sm4_{cbc,ecb,cfb,ofb,ctr}`) --
  50 atoms. Every advertised atom is backed by a real `crypto_one_time` /
  `crypto_one_time_aead` path -- no false claim, all OTP-differential KAT-pinned
  (`tests/cipher_mode_kat.rs`, `tests/rc4.rs`, `tests/legacy_ciphers.rs`). This
  now equals OTP 29.0.1's `crypto:supports(ciphers)` set except for the two AEAD
  SM4 modes `sm4_gcm` / `sm4_ccm` (honest `notsup`; see the deferred note).
  (Fixed in passing: the `cipher_atoms()` builder zipped 36 names against 35
  cached-atom slots, silently dropping `des_ede3_cbc` from the advertised list;
  it is now a single flat list, so `des_ede3_cbc` -- backed since v0.6 -- is
  advertised as intended.)
- `public_keys`: ecdsa, rsa (backed by sign/verify/encrypt/decrypt BIFs) +
  eddsa (Ed25519, backed by `crypto:generate_key(eddsa, ed25519)` +
  `crypto:sign/verify(eddsa, none, ...)`) + ecdh (backed by
  `crypto:generate_key(ecdh, ...)` + `crypto:compute_key(ecdh, ...)`; also
  satisfies the TLS 1.3 gate `tls_record:sufficient_crypto_support/1`).
  `dh` is intentionally *not* advertised even though it is backed
  (`crypto:generate_key(dh, ...)` + `crypto:compute_key(dh, ...)`): it is not a
  TLS-1.3 gate atom and DREAM has no OTP TLS-1.2 handshake path, so advertising
  it would imply a finite-field-DH TLS capability DREAM does not drive.
  Advertising fewer algorithms than are backed is the OTP-conservative
  convention; the DH BIFs remain available to direct callers (SSH kex).
- `curves`: secp256r1, secp384r1, secp521r1, secp256k1, x25519, ed25519 -- all
  backed by `crypto:generate_key`/`compute_key` (p256/p384/p521/k256 ECDH; x25519
  via `x25519-dalek`; ed25519 via `ed25519-dalek` + the eddsa sign/verify BIFs).
  secp256r1/secp384r1/secp521r1/secp256k1 are additionally ECDSA-backed by
  `crypto:sign`/`verify`. The remaining OTP curves (brainpool, binary `sect*`/
  `c2*`, other NIST/SEC primes) have no production pure-Rust backend and are not
  advertised (honest gap -- absent, never claimed-but-wrong).
- `rsa_opts`: rsa_pkcs1_padding + rsa_pkcs1_pss_padding -- both backed by
  `crypto:sign/5` + `crypto:verify/6` (PSS with the digest-length default salt
  and explicit `{rsa_pss_saltlen, N}`; cross-verified against OTP 29.0.1).
- `kems`: mlkem512, mlkem768, mlkem1024 -- all backed by
  `crypto:generate_key(mlkem*, [])` + `crypto:encapsulate_key/2` +
  `crypto:decapsulate_key/3` (RustCrypto `ml-kem`, byte-exact with OTP 29.0.1;
  see `### ML-KEM` below). The `mlkem768x25519` ssh/TLS-1.3 hybrid kex is *not*
  advertised here -- the hybrid combiner lives in the ssh/ssl handshake layer,
  not `crypto:*`; the pure-KEM primitives are its building block.

**`supports` advertisements are crate-backed.** Every atom `supports/*`
advertises has a backing `crypto:*` BIF in this crate: `ecdh`/`x25519` by
`generate_key`/`compute_key`, `eddsa`/`ed25519` by `generate_key(eddsa,
ed25519)` + `sign/verify(eddsa, none, ...)`, `rsa_pkcs1_pss_padding` by
`sign/5`/`verify/6`.
A BEAM caller that uses `supports/1` as a capability gate and then calls
`crypto:generate_key(ecdh, x25519)` or PSS `sign/5` gets a real result, not a
`notsup`. The advertised set also satisfies the OTP TLS-1.3 discovery gate
(`tls_record:sufficient_crypto_support('tlsv1.3')`) used by `ssl:versions/0`.

**PSS option coverage (full parity).** The PSS subset covers: salt length =
digest length by default (overridable to any explicit `N >= 0`),
`{rsa_pss_saltlen, -1}` (RSA_PSS_SALTLEN_DIGEST), `{rsa_pss_saltlen, -2}`
(OpenSSL semantics), and `{rsa_mgf1_md, X}` for any built digest `X` (distinct
from or equal to the signing digest):

- `-2` on SIGN resolves to digest length. OTP-29 probe confirmed: a `-2`-signed
  sha256 PSS signature strict-verifies only under salt length 32, not 222. DREAM
  matches.
- `-2` on VERIFY is implemented as `RSA_PSS_SALTLEN_AUTO` (auto-detect any valid
  salt from the EMSA-PSS structure). OTP probe: all salt lengths 0..=222 verify
  true under saltlen=-2. DREAM matches via `rsa_pss_verify_auto_salt` (inline
  EMSA-PSS EM decode + MGF1 unmask + 0x01 separator scan). KAT vectors for both
  digest-salt and max-salt signatures verified against OTP 29.0.1.
- **`{rsa_mgf1_md, X}` with `X != signing digest` -- IMPLEMENTED.** The `rsa`
  crate ties MGF1 to the signing digest and cannot express a distinct one, so
  DREAM computes EMSA-PSS by hand for this case (`pubkey.rs::emsa_pss_sign` /
  `emsa_pss_verify`): RFC 8017 sec 9.1 EMSA-PSS-ENCODE/VERIFY with the RSA
  primitive as a `BigUint::modpow` (the same operation `mod_pow/3` uses) and an
  MGF1 built over the independent `X` digest. The signing digest is used for
  `mHash` and `H = Hash(M')`; `X` is used only inside MGF1 -- matching
  OTP/OpenSSL, which pair any digest with any MGF1 digest. `X` must be a built
  fixed-length digest (`sha1` / any unknown atom -> `badarg` "Bad digest type").
  Cross-verified against OTP 29.0.1 (`tests/pss.rs`): DREAM `verify/6` accepts an
  OTP sha256-digest / sha512-MGF1 signature, **rejects** it under the default
  sha256 MGF1 (proving the MGF1 digest genuinely varies), and round-trips its own
  distinct-MGF1 `sign/5`. Auto-salt (`-2`) verify also works with a distinct
  MGF1. A matching `X` stays on the fast rsa-crate path (unchanged).

**DH `generate_key/3` explicit-private-key (documented divergence, not silent).**
OTP 29 links OpenSSL 3.0, whose `EVP_PKEY_keygen` *ignores* a caller-supplied DH
private key: `crypto:generate_key(dh, [P,G], PrivKey)` generates a fresh random
scalar on every call and does NOT honour `PrivKey` (probed live against OTP
29.0.1: two calls return distinct keypairs and the returned private key is not
the supplied value -- it is a random ~200-bit scalar even for a MODP group).
DREAM instead honours the supplied private key and re-derives deterministically
(`Pub = G^PrivKey mod P`). This is the more useful contract for a deterministic
VM, so it is kept rather than copying OpenSSL 3.0's surprising no-op. The
divergence is confined to this one explicit-private-key path; the `/2` and
`undefined` paths (fresh random key) match OTP behaviourally, and it never
reaches the wire. The byte-faithful, deterministic part both VMs share is
`compute_key(dh, OthersPublic, MyPrivate, [P,G]) = OthersPublic^MyPrivate mod P`
(OTP honours `MyPrivate` and matches `mod_pow/3` exactly) -- pinned byte-for-byte
in `tests/key_agreement_oracle.rs`.

## Password hashing -- SHIPPED (see `dreamvm-bif-password`)

The "Password hashing strategy" item is **implemented** in its own crate,
`dreamvm-bif-password` (Argon2id / bcrypt / scrypt native kernels + the
`Elixir.Bcrypt.Base:*` / `Elixir.Argon2.Base:*` NIF-stub-MFA intercept). The
full design, the empirically-pinned NIF surface, the `load_nif` special-case,
and the erly-migration note now live in `docs/crates/dreamvm-bif-password.md`
and `crates/dreamvm-bif-password/src/nif.rs`. The original decision record is
preserved below for context.

The open "Password hashing strategy" backlog item is settled:
**ship a native-Rust password-hashing surface** (option (a), the
production answer) and **intercept the well-known community-NIF MFAs**
so unmodified Phoenix/Elixir apps work without a C-NIF ABI.

### Why this is forced

Real Phoenix/Elixir auth (`mix phx.gen.auth`, the dominant path) depends
on a password-hashing library, none of which OTP ships:

- `:bcrypt_elixir` (the `phx.gen.auth` default) -- a C NIF
  (`bcrypt_nif`).
- `:argon2_elixir` -- a C/Rust NIF (`Argon2.Base` -> the `argon2` NIF).
- `:pbkdf2_elixir` -- **pure Elixir over `:crypto:mac/4`**; it needs no
  NIF and already works on DREAM via the existing `pbkdf2` / `mac` BIFs.
  (Verify on the next acceptance touch; no new code expected.)

DREAM has no C-NIF ABI (and `mix`-time NIF compilation against DREAM is
out of v0.6 scope), so a community NIF's `:erlang.load_nif/2` fails and
every `Bcrypt.hash_pwd_salt/1` raises. "Document as a limitation" (option
(c)) means DREAM cannot run the single most common Elixir auth flow --
unacceptable for a production-grade drop-in. Clear NIF-load guidance
(option (b)) is a fallback message, not a fix.

### The design

1. **A native-Rust primitive crate, `dreamvm-bif-password`** (layer 6,
   sibling to this crate). Algorithms, all from the maintained RustCrypto
   password-hash family (same `password-hash` trait family this crate's
   `digest`/`hmac` deps already live in):
   - **Argon2id** via `argon2` (the OWASP-recommended default).
   - **bcrypt** via `bcrypt` (the `phx.gen.auth` default; PHC/`$2b$`
     output).
   - **scrypt** via `scrypt`.
   - PBKDF2 stays in this crate (`:crypto:mac`-backed), already present.

   These crates produce/parse the standard PHC string and bcrypt
   `$2b$`/`$2a$` encodings byte-for-byte, so a hash DREAM writes verifies
   on C BEAM + the community NIF and vice-versa (cross-VM credential
   round-trip is a hard requirement -- a password DB must survive a
   VM swap).

2. **Surfacing: intercept the community-NIF MFAs at the dispatch level**
   (the established `code:*` / `prim_file:*` / `init:*` intercept pattern
   in `dreamvm-interp`). The Elixir wrapper modules (`Bcrypt.Base`,
   `Argon2.Base`, ...) are pure Elixir over a thin NIF module; DREAM
   loads the wrapper `.beam` normally and intercepts only the **NIF-stub
   MFAs** (e.g. `bcrypt_nif:*`, the `argon2` NIF entries), routing them to
   the native impl. This keeps the wrappers' option handling / salt
   generation / encoding exactly as the library author wrote it (so
   library-version differences ride along) and replaces only the C kernel
   -- the same posture as intercepting `prim_file`'s NIF surface rather
   than reimplementing `file.erl`.

   The exact NIF module/function/arity set is **pinned empirically at the
   implementation chunk** against the actual hex packages at their
   `mix.exs`-locked versions (do not fabricate arities from memory --
   `mix deps.get` the packages, read their `*_nif.ex` / `*_nif.erl`, and
   pin both argument acceptance and return shape in a test, per the
   NIF-surface fabricated-shape lesson in test-discipline.md).

3. **Fallback honesty.** For a password NIF DREAM does **not** intercept
   (an unrecognised community lib), the `load_nif/2` failure surfaces a
   clear, actionable error naming the supported set -- option (b) as the
   *residual* path, not the primary one.

This is additive (pure-BEAM password verification is unchanged where it
already works via `:crypto`) and erly-boundary-clean: password hashing is
pure BIF computation with no runtime, so by the erly-boundary test it is a
candidate to live in **erly** long-term (a non-DREAM Rust BEAM node would
want it too). v0.6 ships it as `dreamvm-bif-password`; a later forcing
function migrates the primitive to erly with DREAM keeping the intercept
wiring. Captured here so the chunk has a home; the crate scope doc lands
with the crate (ADR 0005).

## Out of scope

### Out of domain

- **TLS (`ssl`) termination.** Lives in `dreamvm-bif-ssl`.

### Deferred (with engineering reasons)

- **Padding-bearing cipher modes** (`pkcs_padding`, `zero`, `random`) in
  `crypto_init/crypto_update/crypto_final`. Only the no-padding path is wired:
  `crypto_final/1` returns `<<>>`. The padding-bearing modes buffer partial
  blocks and emit/strip a padded final block in OTP; rather than silently ignore
  the `{padding, _}` option (which would yield ciphertext OTP cannot
  round-trip), DREAM rejects the padding-bearing values with `error:notsup` and
  accepts only `{padding, none}` / `{padding, undefined}`. Engineering reason:
  no consumer relies on cipher padding. The OpenSSL-style cross-update block
  buffering the padding path needs is now in place (see "Streaming
  `crypto_update/2` partial-block buffering"), so what remains is the PKCS7/zero
  pad-and-strip on `crypto_final/1`. Promote when a consumer needs it.
- **AES-CCM AEAD mode -- IMPLEMENTED.** `crypto_one_time_aead/{6,7}` for
  `aes_128_ccm`/`aes_192_ccm`/`aes_256_ccm` (+ the `aes_ccm` key-length alias),
  hand-rolled per NIST SP 800-38C (`cipher.rs::ccm_op`: CBC-MAC + CTR over the
  `aes` block cipher, so no `ccm` crate dep is pulled). Variable tag length
  (even 4..=16) and nonce length 7..=13 (L 2..=8, default L=3 for a 12-byte
  nonce). Advertised in `crypto:supports(ciphers)`; a bad tag on decrypt returns
  the atom `error` as a value (the AEAD convention). KAT-pinned byte-for-byte vs
  OTP 29.0.1 in `tests/cipher_mode_kat.rs` (aes_128/256_ccm encrypt + tag,
  8-byte-tag, decrypt round-trip, bad-tag rejection).
- **RC4 (ARC4) -- IMPLEMENTED.** `crypto_one_time(rc4, Key, Data, _)` (the /4
  no-IV form) and the streaming API. Implemented inline (`cipher.rs::Rc4State`:
  the KSA + PRGA are ~15 unencumbered lines, so no `rc4` crate is pulled and the
  cipher-0.4-vs-0.5 ecosystem split is sidestepped). Any non-empty key length;
  an empty key is `badarg` (a documented micro-divergence -- OpenSSL/OTP "accept"
  an empty RC4 key via an out-of-bounds read in the key schedule, which DREAM
  will not fabricate; no real caller uses one). Advertised in
  `crypto:supports(ciphers)`; KAT-pinned vs OTP 29.0.1 in `tests/rc4.rs`
  (Wikipedia vectors + a 300-byte keystream past the S-box wrap + split
  streaming).
- **Legacy block ciphers -- IMPLEMENTED.** single-DES (`des_cbc`/`des_ecb`/
  `des_cfb`), `des_ede3_cfb`, blowfish (`blowfish_cbc`/`blowfish_ecb`/
  `blowfish_cfb64`/`blowfish_ofb64`), `rc2_cbc`, and the SM4 family
  (`sm4_cbc`/`sm4_ecb`/`sm4_cfb`/`sm4_ofb`/`sm4_ctr`) are wired through
  `crypto:crypto_one_time/{4,5}` + the streaming API. Each mode is hand-rolled
  over the raw cipher-0.4 block function (`cipher.rs::LegacyCipherState` +
  `blk_cbc`/`blk_ecb`/`blk_cfb`/`blk_ofb`/`blk_ctr`), the same posture as
  `des_ede3_cbc` / AES-CFB/OFB: single-DES + 3DES-CFB ride the already-present
  `des` 0.8 crate; blowfish/sm4/rc2 add `blowfish` 0.9 / `sm4` 0.5 / `rc2` 0.8
  (all cipher-0.4-compatible, so no risky cipher-0.5 workspace bump). Details:
  - **Byte order / key bits.** Blowfish is big-endian (`blowfish::Blowfish`
    default = OpenSSL EVP_bf byte order). RC2 effective key bits = key length * 8
    (matching OTP's `EVP_CTRL_SET_RC2_KEY_BITS`, verified against
    `lib/crypto/c_src/api_ng.c`); a 5-byte and a 16-byte key give distinct
    ciphertext. A >128-byte RC2 key is `badarg` (the `rc2` crate's 128-byte key
    schedule; OTP truncates to the same schedule -- a benign micro-edge no real
    caller hits).
  - **Modes.** CBC/ECB process whole blocks only and drop a trailing partial
    block, so an unaligned input yields the block-aligned prefix (`<<>>` for a
    sub-block input), matching OTP's no-padding EVP behaviour (probed:
    `crypto_one_time(des_cbc, K8, IV8, <<"abc">>, true) =:= <<>>`). CFB is the
    OpenSSL cfb64 (8-byte block) / cfb128 (SM4, 16-byte block) byte-stream
    (arbitrary length, feedback register fills byte-by-byte). OFB and CTR (SM4)
    are the analogous byte-streams. All KAT-pinned byte-for-byte vs OTP 29.0.1
    (encrypt + decrypt round-trip, multi-block, sub-block-stream, RC2 key-bits,
    unaligned-prefix, streaming == one-shot) in `tests/legacy_ciphers.rs`.
  - **Not wired: `sm4_gcm` / `sm4_ccm`.** OTP also advertises these two AEAD SM4
    modes. They would need the AEAD wiring path (SM4 block through GCM/CCM), a
    separate deliverable from the block/stream modes here; they stay `notsup`
    (loud) until wired. All other SM4 modes are covered.
- **`crypto:scrypt/6` -- NOT an OTP crypto BIF.** OTP 29's `crypto` module does
  NOT export `scrypt` (probed: `crypto:scrypt(...)` -> `{error, undef}`, and
  `scrypt` is absent from `crypto:module_info(exports)`). Adding a `crypto:scrypt`
  BIF would be a DREAM-only surprise (a function OTP lacks), violating the
  no-surprises parity bar, so it is intentionally NOT added -- matching OTP's
  absence IS the parity outcome. (scrypt-as-password-hash is a separate concern
  and already ships in `dreamvm-bif-password` via the `scrypt` crate.)
- **ECDSA/ECDH over brainpool and binary (`sect*`/`c2*`) curves.**
  Engineering reason: `backend-impossible-in-pure-Rust`. The RustCrypto
  `bp256`/`bp384` brainpool crates ship `wip-arithmetic-do-not-use` field
  arithmetic (wiring a crypto backend on it would be worse than an honest
  `notsup`); `brainpoolP512r1` and the GF(2^m) binary curves have no crate at
  all. `sign/4`, `verify/5`, `generate_key/{2,3}`, and `compute_key/4` return
  `notsup` for these (OTP would succeed -- a documented backend residual, never a
  silent wrong answer). The NIST prime curves secp256r1/secp384r1/secp521r1 and
  the Koblitz curve secp256k1 ARE wired (`p256`/`p384`/`p521`/`k256`).
- **X448 / Ed448 key exchange** -- `crypto:generate_key(ecdh, x448, ...)` and
  friends. Engineering reason: no Rust X448/Ed448 backend is a workspace
  dependency yet (`x25519-dalek` covers X25519 only). Raises `notsup`, matching
  OTP on an OpenSSL build without the curve. (X25519 is now backed -- see the
  `compute_key/4` / `generate_key` BIF entries above.)
- **DSS (DSA) signing/verification.** Engineering reason: deprecated in OTP 27+;
  no v0.6 acceptance path exercises it.
- **`crypto:hash_init/update/final` for XOF -- copy-on-update semantics.** The
  fixed-length streaming hash uses copy-on-update (functional). XOF hash_init states
  are also copy-on-update (cloned on each `hash_update`). This matches functional
  BEAM term semantics. OTP's NIF implementation is destructive; the copy-on-update
  vs destructive distinction is only observable under aliasing, which pure BEAM code
  cannot produce for NIF resources. Documented as a known deviation.
- **OpenSSL backend.** `ring` + RustCrypto covers the v0.6 target.
- **`public_key:pem_entry_decode/2` for legacy-cipher encrypted PEM.** The
  PBES2 **AES-128-CBC, AES-192-CBC, AES-256-CBC, and DES-EDE3-CBC** paths are
  implemented and differential-tested against OTP 29.0.1 (`enc_oid_to_cipher`
  resolves all four; `pbes2_decrypt_from_params` dispatches AES-CBC (16-byte
  block, `cbc_decrypt`) vs DES-EDE3-CBC (8-byte block,
  `cipher::des_ede3_cbc_decrypt`) on the encryption-scheme OID). AES-192 rides
  the existing 24-byte-key AES-CBC path; DES-EDE3-CBC recovers the byte-identical
  inner key OTP recovers (`tests/legacy_pkcs8_decrypt.rs`, differential anchor =
  a single RSA modulus both schemes and OTP 29.0.1 agree on). **Legacy PBES1
  (PKCS#5 v1.5) is now implemented** (gap #243a): all four MD5/SHA-1 x DES/RC2
  OIDs OTP 29 decrypts -- `pbeWithMD5AndDES-CBC` (`{pkcs-5 3}`),
  `pbeWithMD5AndRC2-CBC` (`{pkcs-5 6}`), `pbeWithSHA1AndDES-CBC` (`{pkcs-5 10}`),
  `pbeWithSHA1AndRC2-CBC` (`{pkcs-5 11}`). `pem_decode/1` emits the OTP
  cipher-info shape `{Cipher, {{'PBEParameter', <<Salt>>, Count}, md5|sha}}`
  (`parse_pbes1_der` / `build_pbes1_cipher_info`), and `pem_entry_decode/2` runs
  the PKCS#5 v1.5 PBKDF1 derive (`T_1 = H(Password||Salt)`, `T_i = H(T_{i-1})`
  for `i` in `2..=Count`; `Key = T_Count[0..8]`, `IV = T_Count[8..16]`) then
  DES-CBC / RC2-CBC decrypt (`cipher::des_cbc_decrypt` / `rc2_cbc_decrypt`,
  the latter at 64-bit effective key) + PKCS#7 unpad (`pbes1_decrypt`). RC2 uses
  the crate's existing legacy-cipher primitive; MD5/SHA-1 use `hash::digest_fixed`.
  Differential-tested against OTP 29.0.1 (`pki.rs` tests `pbes1_*_decodes_like_otp`,
  anchor = the exact 32-byte P-256 scalar OTP recovers from all four fixtures).
  The MD2 PBES1 OIDs (`{pkcs-5 1}`/`{pkcs-5 4}`) stay `notsup` -- OTP's
  `pubkey_pbe:decrypt_parameters/2` has no clause for them either, so matching
  its error IS the parity outcome. Wrong-password decode raises `error:badarg`
  (the recovered plaintext fails PKCS#7 unpad / ASN.1 decode); OTP surfaces the
  same failure as an `error:{badmatch, {error, {asn1, ...}}}` from its
  `PKCS-FRAME` decode -- both error on a wrong password, DREAM's reason atom is
  the crate's honest-`badarg` posture, not OTP's internal ASN.1 wrapper.
- **PKCS#12 (`.p12`/`.pfx`) cert-bundle loading -- no OTP surface to match.**
  OTP 29's `public_key` module exposes **no** PKCS#12 function (probed:
  `public_key:module_info(exports)` has zero `pkcs12`/`p12` entries; OTP has no
  `pkcs12`-loading BIF -- `.p12` import is external tooling / `openssl pkcs12`
  conversion). Under the no-surprises parity bar, adding a native
  `public_key:pkcs12_*` BIF would be a DREAM-only surprise (a function OTP
  lacks), exactly the `crypto:scrypt` situation above -- so **matching OTP's
  absence IS the parity outcome**, and no PKCS#12 BIF is added. (If a `.p12`
  import path ever becomes a DREAM-only value-add, it belongs in the v0.9
  DREAM-beyond-BEAM bucket with its own ADR, not the v0.7 parity program.)
- **`public_key:der_decode/2` for PKCS#7/OCSP types.** Engineering reason:
  no acceptance consumer; TLS cert chain validation runs in rustls.
  (`PrivateKeyInfo`/PKCS#8 is now implemented: RSA and EC unwrap to their
  inner record shapes, and the Edwards curves (ed25519 / ed448, OIDs
  1.3.101.112 / 1.3.101.113) unwrap their `CurvePrivateKey` to an
  `#'ECPrivateKey'{version=1, ...}` -- both encode AND decode directions,
  byte-exact with OTP, so an `ssh_host_ed25519_key` host key loads and writes.)
  **`CertificateList` (CRL) is now implemented** -- see the CRL note below.
- **Typed extension records in the certificate decode.** The plain
  `der_decode('Certificate', _)` returns extensions as
  `[{'Extension', Oid, Critical, <<RawValue>>}]` with the raw `extnValue` DER --
  byte-exact with OTP's bare ASN.1 decode (OTP does NOT deep-decode extension
  values in `der_decode/2` either). Deferred = the deeply-transformed
  `pkix_decode_cert(Der, otp)` shape, which renders SPKI as
  `'OTPSubjectPublicKeyInfo'` / `'PublicKeyAlgorithm'` with a deep-decoded key
  record and (for some types) typed extension records. Engineering reason: no
  acceptance consumer pattern-matches on the deep OTP transform; the bare
  `der_decode/{Certificate,OTPCertificate}` decodes are byte-exact and cover the
  cert-pinning / inspection use cases. Promote when a consumer needs the
  `pkix_decode_cert(_, otp)` deep form.
- **`public_key:pkix_path_validation/3` -- pure-BEAM chain logic above the leaf.**
  The native `crypto:verify/{5,6}` **leaf** the chain calls is now correct for
  RSA and ECDSA cert signatures (any digest x any wired curve -- see "The
  `crypto:verify/5` -> `pkix_path_validation/3` chain" above), so the common
  Phoenix / web-PKI path validates correctly. The chain *logic* itself
  (name-constraint / policy-tree processing, end-to-end `pkix_path_validation/3`
  run inside the VM) is OTP `public_key.beam` bytecode -- it belongs to
  acceptance/integration tests, not this crate. The EdDSA leaf is now resolved
  for **Ed25519** (`crypto:verify(eddsa, none, ...)`; see "EdDSA (Ed25519)
  sign/verify"). Remaining leaf gaps that would still break a non-standard
  chain: DSS / ed448 / Ed25519ph / ML-DSA leaf algorithms (DREAM's verify
  supports `rsa`/`ecdsa`/Ed25519). RSASSA-PSS certs with a distinct MGF1 md are
  now handled (see "PSS option coverage"). Each is `backend-impossible-in-pure-
  Rust` today, not `no-consumer`: **ed448** has no mature pure-Rust *signature*
  crate (`ed448-goldilocks` 0.9 is curve arithmetic only -- see the EdDSA
  Deferred note); **DSS/DSA** is deprecated in OTP 27+ with no consumer;
  **ML-DSA** (FIPS 204) has no production pure-Rust verifier wired. All raise
  loud (`notsup`), not a silent wrong answer; routed to the backlog.

## Definition of done (v0.6 extended surface)

- [x] `crypto:hash/2` now supports blake2b (64 bytes) and blake2s (32 bytes).
- [x] `crypto:hash_final_xof/2` implemented; `hash_init/1` accepts shake128/shake256.
- [x] `crypto:mac/4` extended to cmac (AES-CMAC) and poly1305.
- [x] `crypto:crypto_init/{3,4}`, `crypto_update/2`, `crypto_final/1` for AES-CBC/CTR.
- [x] `crypto:crypto_one_time/{4,5}` one-shot cipher.
- [x] `crypto:crypto_one_time_aead/{6,7}` AEAD for AES-GCM and ChaCha20-Poly1305.
- [x] `crypto:mod_pow/3` implemented via `num-bigint::BigUint::modpow`.
- [x] `crypto:public_encrypt/4`, `crypto:private_decrypt/4` (RSA PKCS1v1.5 + OAEP).
- [x] `crypto:sign/4` (RSA + ECDSA secp256r1/secp384r1).
- [x] `crypto:verify/5` (RSA + ECDSA).
- [x] `crypto:sign/5` + `crypto:verify/6` (RSA PKCS#1 v1.5 + PSS subset).
      PSS covers: matching MGF1, saltlen default/explicit/`-1`/`-2` on sign
      (digest length) and saltlen `-2` on verify (RSA_PSS_SALTLEN_AUTO:
      auto-detects any valid salt from EMSA-PSS structure). KAT vectors
      cross-verified against OTP 29.0.1 for digest-salt and max-salt (222-byte)
      signatures.
- [x] `crypto:generate_key(ecdh, x25519)` + `crypto:compute_key(ecdh, ...)`
      (x25519 via `x25519-dalek`, secp256r1/secp384r1 ECDH; RFC 7748 KAT).
- [x] `supports/*` audited; advertises only wired algorithms.
- [x] Oracle entries for blake2b/blake2s added; old "deferred-notsup" entries replaced.
- [x] All tests green (39 oracle test entries + constructed-input tests + 3 new PSS saltlen-auto KAT tests).
- [x] Scope doc updated; deferred items documented with engineering reasons.
      PSS is now full-parity: distinct `{rsa_mgf1_md, X}` (X != signing digest)
      is handled by the hand-rolled EMSA-PSS path (`emsa_pss_sign`/`_verify`),
      cross-verified against OTP 29.0.1 -- see "PSS option coverage" above.

## v0.6 `:public_key` essential surface (#pk-1 / #pk-2 / #pk-3)

Native Rust BIFs in `src/pki.rs` covering the v0.6 essential subset for
JWT validation, hex.pm cert pinning, and Phoenix mutual-auth.

### BIF surface

- **`public_key:pem_decode/1`** (#pk-1): parse PEM binary into
  `[{Tag, DerBin, not_encrypted | {Cipher, Salt}}]`. The main pass is a
  generic `BEGIN <label>`/`END` section scanner (`extract_plain_pem_sections`)
  that keeps the raw base64-decoded DER for EVERY OTP-recognised label, exactly
  like `pubkey_pem:decode/1` (OTP does NOT validate the inner ASN.1 at
  `pem_decode/1` time). The label set mirrors `pubkey_pem:asn1_type/1`:
  `Certificate`, `RSAPrivateKey`, `RSAPublicKey`, `SubjectPublicKeyInfo`,
  `PrivateKeyInfo`, `ECPrivateKey`, `EcpkParameters` (`EC PARAMETERS`),
  `DSAPrivateKey`, `DHParameter` (`DH PARAMETERS`), `CertificateList`,
  `CertificationRequest`, `ContentInfo` (`PKCS7`). Encrypted sections are
  handled by dedicated pre-passes (`EncryptedPrivateKeyInfo` PKCS#8 and the
  legacy `Proc-Type: 4,ENCRYPTED` DEK-Info form). Entries come out in PEM
  appearance order. Earlier this pass used `rustls-pemfile`
  `read_one_from_slice`, which silently DROPPED every label it had no typed
  `Item` variant for (`EC PARAMETERS`, `DH PARAMETERS`, `RSA PUBLIC KEY`,
  `PKCS7`, `DSA PRIVATE KEY`) -- a divergence from OTP, now fixed and
  differential-tested (`pem_decode_keeps_ec_parameters_entry`). (The
  cert-only `cacerts` path still uses `rustls-pemfile` for `Certificate`
  extraction, which it models.) OTP reference: `pubkey_pem:decode/1`,
  `pubkey_pem:asn1_type/1`.

- **`public_key:pem_entry_decode/1,2`** (#pk-1/#pk-2): decode a single
  PEM entry tuple to an OTP record shape. Handles `not_encrypted` entries
  (der_decode of the inner DER) and PBES2-encrypted PKCS#8 entries
  (`{Tag, CryptDer, {CipherName, _}}` -> PBKDF2 derive + AES-CBC decrypt +
  PKCS#7 unpad -> inner key record). Supported PBES2 ciphers: **AES-128-CBC**
  and **AES-256-CBC** (both differential-tested against OTP 29.0.1; AES-192-CBC
  and DES-EDE3 ride the same PBES2 path). **Legacy PBES1 (PKCS#5 v1.5) is now
  wired** (gap #243a) -- the four MD5/SHA-1 x DES/RC2 envelopes decrypt to the
  same key OTP recovers; see the PBES1 note under "Deferred / out of scope".
  **`/1` vs `/2` SubjectPublicKeyInfo asymmetry (matched).** OTP's `/1` has a
  SPECIAL first clause (`public_key.erl:460`) for a `'SubjectPublicKeyInfo'`
  entry: it DEEP-decodes the SPKI into the concrete key record --
  `{'RSAPublicKey', N, E}` for RSA, `{#'ECPoint'{point=Bytes}, Curve}` for EC.
  `/2`'s `not_encrypted` clause (`public_key.erl:499-501`) does NOT deep-decode;
  it is plain `der_decode(Asn1Type, Der)`, returning the RAW
  `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier', AlgOid, Params}, KeyDer}`
  record (RSA params -> the atom `'NULL'`; EC params -> `{namedCurve, OidTuple}`).
  Live probe (OTP 29.0.1): `pem_entry_decode/1 =:= /2` is `false` for an SPKI
  entry. DREAM routes the two arities through separate paths -- `/1` calls the
  SPKI deep-decoder, `/2` (and `der_decode/2`) call the raw decoder -- so both
  match OTP. **Deep-decode now also covers DSA / ML-DSA / ML-KEM** (gap #243b),
  all differential-tested against OTP 29.0.1 (`pki.rs` tests
  `spki_deep_{mldsa44,mlkem512,dsa}_matches_otp`):
  - **ML-DSA** (OIDs 2.16.840.1.101.3.4.3.{17,18,19}) ->
    `{'ML-DSAPublicKey', mldsa44|mldsa65|mldsa87, <<RawKey>>}` -- the record wraps
    the SPKI subjectPublicKey BIT STRING content verbatim under the param-set atom
    (`mldsa_oid_to_param_set`).
  - **ML-KEM** (OIDs 2.16.840.1.101.3.4.4.{1,2,3}) ->
    `{'ML-KEMPublicKey', mlkem512|mlkem768|mlkem1024, <<RawKey>>}` (same shape,
    `mlkem_oid_to_param_set`).
  - **DSA** (id-dsa 1.2.840.10040.4.1) -> `{Y, {'Dss-Parms', P, Q, G}}` -- a pure
    ASN.1 big-integer decode (`decode_dsa_spki_deep`), no DSA primitive needed.
  **SLH-DSA SPKI stays deferred** (`/1` raises honest `notsup`): no production
  pure-Rust SLH-DSA verifier is wired (consistent with the crate's SLH-DSA
  posture -- see the ML-DSA / SLH-DSA sections), so DREAM cannot fabricate the
  `{'SLH-DSAPublicKey', ...}` record. Promote when an SLH-DSA backend lands.
  **Error-class parity (OTP 29.0.1):** OTP's `pem_entry_decode/{1,2}` is a set
  of guarded pure-BEAM clauses with no catch-all
  (`lib/public_key/src/public_key.erl:460-520`); an entry shape that matches no
  clause head -- a non-3-tuple, a non-atom tag, a non-binary Der, an
  already-decoded record (e.g. an 11-tuple `#'RSAPrivateKey'{}`), or a garbage
  third field -- raises `error:function_clause`. DREAM's native BIF mirrors
  this: the clause-head shape guards raise `function_clause` (NOT `badarg`).
  There is **no already-decoded passthrough** -- probed against OTP 29.0.1,
  `pem_entry_decode(AlreadyDecodedRecord, "")` raises `function_clause`, it does
  not return the record unchanged.
  OTP reference: `public_key:pem_entry_decode/1,2`,
  `lib/public_key/src/pubkey_pbe.erl` (PBES2 decode).

- **`public_key:der_decode/2`** (#pk-2): decode DER bytes for a named
  ASN.1 type atom. Supported types:
  - `'Certificate'`: returns the PLAIN `#'Certificate'{}` record
    `{'Certificate', #'TBSCertificate'{}, #'Certificate_algorithmIdentifier'{}, Sig}`.
    `'OTPCertificate'`: the same byte-for-byte with four outer record tags
    swapped (`'OTPCertificate'`, `'OTPTBSCertificate'`,
    `'OTPTBSCertificate_signature'`, `'OTPCertificate_signatureAlgorithm'`) --
    the bare ASN.1 decode, NOT the deeply-transformed `pkix_decode_cert(_, otp)`
    shape. Backend: hand-coded raw-DER walk (x509-parser normalises away the
    ASN.1 string types, the original time strings, and the open-type algorithm
    parameters that OTP's generated decoder preserves). TBSCertificate fields:
    version, serialNumber, signature `{Tag, AlgOid, Params}`, issuer
    (rdnSequence with typed string values e.g. `{printableString, Charlist}` /
    `{utf8String, <<Bytes>>}`). The bare-string attribute OIDs render WITHOUT a
    CHOICE wrapper, matching OTP's generated `OTP-PUB-KEY` decoder: `countryName`
    (2.5.4.6) and `serialNumber` (2.5.4.5) are `PrintableString`, `domainComponent`
    (0.9.2342.19200300.100.1.25) and `emailAddress` (1.2.840.113549.1.9.1) are
    `IA5String` -- all four decode to a BARE charlist (e.g. `{2,5,4,6},"US"`),
    while the `DirectoryString` attributes (CN/O/OU/L/ST/...) keep
    `{utf8String, _}` / `{printableString, _}`. (An earlier version wrapped
    every value in a `{Type, _}` CHOICE -- a silent divergence from OTP for the
    four bare attributes, now fixed: `der_decode_certificate_country_name_is_bare_charlist`.)
    validity `{utcTime|generalTime, TimeStr-charlist}` (the ORIGINAL ASN.1 time
    string as a charlist, e.g. `"260620014915Z"` -- byte-exact with OTP, NOT a
    normalised timestamp),
    subject, subjectPublicKeyInfo (RAW BIT STRING key, NOT deep-decoded),
    issuerUniqueID / subjectUniqueID / extensions (`asn1_NOVALUE` when absent,
    else `[{'Extension', Oid, Critical, <<RawValue>>}]`). AlgorithmIdentifier
    `parameters` render as `asn1_NOVALUE` when absent, `{asn1_OPENTYPE, <<TLV>>}`
    when present (a DER NULL -> `{asn1_OPENTYPE, <<5,0>>}`). Verified byte-exact
    vs OTP 29.0.1 `der_decode/2`. The OTP `OTPCertificate` deep-transform
    (`'OTPSubjectPublicKeyInfo'` / `'PublicKeyAlgorithm'` with a deep-decoded key,
    as `pkix_decode_cert(_, otp)` produces) is a separate, larger surface -- see
    the "Deferred" notes.
  - `'RSAPublicKey'`: returns `{'RSAPublicKey', N, E}` (integers).
    Backend: `rsa::pkcs1::DecodeRsaPublicKey`.
  - `'RSAPrivateKey'`: returns `{'RSAPrivateKey', 0, N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}`.
    Backend: `rsa::pkcs1::DecodeRsaPrivateKey`.
  - `'SubjectPublicKeyInfo'`: returns the RAW SPKI record
    `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier', AlgOid, Params}, KeyDer}`
    (RSA params -> `'NULL'`; EC params -> `{namedCurve, OidTuple}`). This is the
    plain ASN.1 decode -- it does NOT deep-decode into the concrete key record.
    The deep decode (`{'RSAPublicKey', N, E}` / `{#'ECPoint'{}, Curve}`) is what
    `pem_entry_decode/1` (and ONLY `/1`) layers on top -- see the
    `pem_entry_decode/1,2` entry above for the `/1` vs `/2` asymmetry.
  - `'ECPrivateKey'`: returns `{'ECPrivateKey', ecPrivkeyVer1, PrivKey, {'namedCurve', OidTuple}, PubKey|asn1_NOVALUE, asn1_NOVALUE}`.
    OTP record (6-tuple): `{version=ecPrivkeyVer1, privateKey, parameters, publicKey, attributes=asn1_NOVALUE}`.
    OTP ASN.1: `lib/public_key/asn1/ECPrivateKey.asn1`; record: `lib/public_key/include/public_key.hrl:ECPrivateKey`.
    Backend: hand-coded minimal SEC1 DER parser (neither x509-parser nor rsa
    expose SEC1 private key parsing).
  - `'EcpkParameters'`: the `EC PARAMETERS` PEM body (an `ECParameters` CHOICE).
    For a named curve (the common case) it is a bare OID -> `{namedCurve, OidTuple}`
    (OTP 29.0.1: `{namedCurve, {1,2,840,10045,3,1,7}}` for prime256v1). Explicit
    (`specifiedCurve`) params are exotic, have no v0.6 consumer, and raise honest
    `badarg`. OTP ASN.1: `lib/public_key/asn1/ECPrivateKey.asn1` (`ECParameters`).
  - `'DHParameter'`: the `DH PARAMETERS` PEM body. Returns
    `{'DHParameter', Prime, Base, PrivateValueLength}` with the optional
    `privateValueLength` rendered as `asn1_NOVALUE` when absent (byte-exact vs
    OTP 29.0.1). OTP ASN.1: `lib/public_key/asn1/PKCS-3.asn1`. (Both `EcpkParameters`
    and `DHParameter` became reachable once `pem_decode/1` stopped dropping their
    entries; previously `der_decode` raised the generic `badarg` for them -- a
    divergence from OTP, now fixed: `der_decode_ecpk_parameters_named_curve`,
    `der_decode_dh_parameter_shape`.)
  - Unknown types: `error:{badarg, {unknown_type, Asn1Type}}`.
  OTP reference: `public_key:der_decode/2`.

- **`public_key:verify/4`** (#pk-3): verify a digital signature using
  OTP public key record shapes. Accepted key forms:
  - `{'RSAPublicKey', N, E}` -> dispatches to `crypto:verify(rsa, DigestType, Msg, Sig, [E, N])`.
  - `{{'ECPoint', Point}, {'namedCurve', OidTuple}}` -> ECDSA via
    `crypto:verify(ecdsa, DigestType, Msg, Sig, [Point, CurveAtom])`.
  - `{'RSAPrivateKey', _, N, E, ...}` -> uses public components (N, E) via RSA path.
  Recognized curves: secp256r1 (OID 1.2.840.10045.3.1.7), secp384r1 (OID 1.3.132.0.34).
  Delegates to `crate::pubkey::bif_verify_5_shim` which is already the
  `crypto:verify/5` native implementation.
  OTP reference: `public_key:verify/4`, `format_verify_key/1`.

- **`public_key:der_encode/2`**: the inverse of `der_decode/2`. Re-encodes the
  OTP record shapes DREAM decodes back to byte-exact DER. Supported types:
  `'Certificate'`, `'OTPCertificate'`, `'RSAPublicKey'`, `'RSAPrivateKey'`,
  `'ECPrivateKey'`, `'SubjectPublicKeyInfo'`. The encoders are hand-written
  minimal-DER (definite length, minimal-length INTEGER with the leading-zero
  rule, the BIT STRING unused-bits byte) so the wire bytes match OTP exactly.
  Round-trip holds: `der_encode(T, der_decode(T, Der)) == Der` for OTP-produced
  DER (verified vs OTP 29.0.1 for RSA priv/pub, EC priv, raw SPKI, and full
  RSA/EC `'Certificate'` / `'OTPCertificate'` -- see the cert re-encode note
  below). OTP reference: `public_key:der_encode/2`.

### `'Certificate'` / `'OTPCertificate'` re-encode (byte-exact round-trip)

`der_encode('Certificate', _)` and `der_encode('OTPCertificate', _)` re-encode a
decoded cert record back to byte-exact DER (`encode_certificate` in `pki.rs`),
the inverse of the plain-cert decode walk. OTP itself round-trips a DER cert
byte-for-byte (`der_encode(T, der_decode(T, Der)) == Der`) because the plain
record preserves every field losslessly: the validity times as their original
ASN.1 time charlists, the `AlgorithmIdentifier` parameters as raw
`{asn1_OPENTYPE, <<TLV>>}` open types, each extension `extnValue` as its raw
OCTET STRING content, and the SPKI / signature as raw BIT STRING bytes. DREAM's
decode already matches OTP's record byte-for-byte (pinned above), so a
byte-exact decode->encode is parity with OTP's generated `OTP-PUB-KEY:enc_*`.
The encoder emits canonical DER: `[0]` version omitted for `v1` (DEFAULT),
minimal two's-complement `serialNumber` (bignum-capable), `critical BOOLEAN`
emitted only when TRUE (DEFAULT FALSE omitted), extensions wrapped in `[3]
EXPLICIT`. It reads the record positionally, so the plain and `OTP*` tag sets
share one path. Differential-verified vs OTP 29.0.1 and pinned in
`pki.rs::cert_der_encode_round_trips_byte_exact` over real RSA-2048/sha256,
EC-P256/sha256, and EC-P384/sha384 self-signed certs (with multi-attribute
subjects incl. `emailAddress`/`countryName`, SKI/AKI/SAN, and critical
basicConstraints/keyUsage), both `'Certificate'` and `'OTPCertificate'`.

**Bare-string tag fix (in passing).** OTP's decoder renders the four bare-string
`Name` attributes (`countryName`, `serialNumber` -> `PrintableString`;
`domainComponent`, `emailAddress` -> `IA5String`) as a plain charlist with the
concrete string tag dropped. The Name encoder (`enc_atav`, also used by the CSR
codec) now re-derives that tag from the attribute OID
(`bare_string_tag_for_oid`) instead of unconditionally emitting
`PrintableString` -- so an `emailAddress` / `domainComponent` subject attribute
re-encodes as `IA5String`, byte-exact. (Previously the shared `enc_name` would
mis-tag those two as `PrintableString`.)

**Stays a loud `notsup`/`badarg`:** a `Name` attribute whose value OTP rendered
as a *bare binary* -- an ASN.1 string type outside {`utf8String`,
`printableString`, `ia5String`, `teletexString`} and outside the four
bare-string OIDs -- cannot be re-encoded, because the concrete string tag was
dropped on decode and cannot be reconstructed (`enc_atav_value` raises `badarg`
for a non-charlist/non-binary value). This is exotic in practice; the common web
PKI / Phoenix string types all round-trip. A non-DER (BER) source cert does not
round-trip -- but OTP does not round-trip those either, so matching is parity.

- **`public_key:pem_entry_encode/2`**: `pem_entry_encode(Asn1Type, Entity) ->
  {Asn1Type, DerBin, not_encrypted}`. For `'SubjectPublicKeyInfo'` it wraps a
  concrete public-key record into the SPKI envelope -- both RSA
  (`{'RSAPublicKey', N, E}` -> {rsaEncryption, NULL} AlgorithmIdentifier) and EC
  (`{#'ECPoint'{point=Point}, {namedCurve, OID}}` -> {id-ecPublicKey, namedCurve}
  AlgorithmIdentifier, the uncompressed point as the BIT STRING). The EC path is
  curve-generic -- it threads the `{namedCurve, OID}` tuple straight into the
  AlgorithmIdentifier -- and is differential-pinned byte-for-byte vs OTP 29.0.1
  for the three NIST prime curves **P-256 / P-384 / P-521** (OIDs
  `{1,2,840,10045,3,1,7}` / `{1,3,132,0,34}` / `{1,3,132,0,35}`). A non-`namedCurve`
  ECParam (explicit-params or an unmodelled key type) raises honest `notsup`. For
  other types it delegates to `der_encode/2`. Byte-exact vs OTP 29.0.1.
  OTP reference: `public_key:pem_entry_encode/2`.

- **`public_key:pem_entry_encode/3`**: `pem_entry_encode(Asn1Type, Entity,
  {CipherInfo, Password})`. Implements the legacy OpenSSL "DEK-Info" encrypted
  form -- `CipherInfo = {Cipher, Salt}` where `Cipher` is `"AES-128-CBC"` or
  `"AES-256-CBC"` (string) and `Salt` is a 16-byte binary. Emits the
  `Proc-Type: 4,ENCRYPTED` / `DEK-Info: <Cipher>,<UpperHexSalt>` PEM header
  block; key is derived with OpenSSL's `EVP_BytesToKey` (MD5, no iteration,
  KDF over the FIRST 8 SALT BYTES per PKCS5_SALT_LEN), IV is the full 16-byte
  salt. Byte-exact vs OTP 29.0.1 and round-trips through `pem_entry_decode/2`
  (DREAM<->OTP both directions). Also implements the **PBES2** PKCS#8
  `EncryptedPrivateKeyInfo` form (RFC 8018) -- `CipherInfo = {Cipher,
  #'PBES2-params'{}}` with `Cipher` `"AES-128-CBC"`/`"AES-256-CBC"` and the
  PBES2-params record carrying salt, iteration count, PRF
  (`hmacWithSHA{1,224,256,384,512}`) and the encryption-scheme IV. Like OTP,
  PBES2 is modelled only over a `'PrivateKeyInfo'` entity; DREAM has no
  `#'PrivateKeyInfo'{}` record DER encoder, so the entity is the raw PKCS#8
  `PrivateKeyInfo` DER binary (the same bytes OTP's
  `der_encode('PrivateKeyInfo', Record)` yields). The emitted
  `EncryptedPrivateKeyInfo` DER is byte-exact with OTP (pinned-salt/IV golden);
  the encrypted blob round-trips both directions (OTP decodes DREAM's output,
  DREAM decodes OTP's). The produced entry is the DREAM-internal shape
  `{'PrivateKeyInfo', EncData, {pbes2_epki, EpkiDer}}` that `pem_encode/1`
  recognises to emit the `ENCRYPTED PRIVATE KEY` body. Legacy **PBES1**
  (`{#'PBEParameter'{}, _}`) is SCOPED OUT on the encode side (obsolete RC2/DES,
  no PBKDF2; DREAM ships no RC2/DES) and raises `notsup`. OTP reference:
  `public_key:pem_entry_encode/3`, `do_pem_entry_encode/4`,
  `pubkey_pem:cipher/3` + `encode_encrypted_private_keyinfo/2`,
  `pubkey_pbe:encode/4` + `encrypt_parameters/2` + `password_to_key_and_iv/3`,
  `lib/public_key/asn1/PKCS5v2-0.asn1`.

- **`public_key:pem_encode/1`**: `pem_encode([{Asn1Type, DerBin,
  not_encrypted | {Cipher, Salt}}]) -> PemBin`. Wraps each DER entry in
  `-----BEGIN X-----` / base64 (64-column) / `-----END X-----` framing with LF
  line endings and the trailing blank line OTP emits; emits the DEK-Info header
  block for the legacy-encrypted `{Cipher, Salt}` third-field form. Byte-exact
  vs OTP 29.0.1 (RSA priv, SPKI, EC priv, EC SPKI, and AES-{128,256}-CBC
  DEK-Info goldens). Round-trips through `pem_decode/1` (which now recognises
  the `Proc-Type: 4,ENCRYPTED` DEK-Info sections). The PBES2 ENCRYPTED-PRIVATE-
  KEY encode form is scoped out (see `pem_entry_encode/3`).
  OTP reference: `public_key:pem_encode/1`, `pubkey_pem:encode/1`.

- **`public_key:sign/3,4`**: `sign(Msg, DigestType, Key[, Options])`. Converts
  an OTP private-key record (`#'RSAPrivateKey'{}` -> `[E, N, D]`;
  `#'ECPrivateKey'{}` -> `[PrivKey, Curve]`) to the `crypto:sign/4,5` key-list
  form and delegates. RSA PKCS#1 v1.5 is deterministic (byte-exact with OTP
  29.0.1 for sha256/sha512); ECDSA is nondeterministic (verified
  cross-direction via `public_key:verify`). `Options` forwards to `crypto:sign/5`
  (RSA PSS padding).
  OTP reference: `public_key:sign/3,4`, `format_sign_key/1`.

- **`public_key:cacerts_get/0` + `cacerts_load/0,1` + `cacerts_clear/0`** (OS
  trust store, OTP 25.1+). `cacerts_get/0 -> [#cert{}]` returns the OS CA bundle
  as a list of `combined_cert()` records (`{cert, Der, OtpCert}` where `Der` is
  the raw DER binary and `OtpCert` is the `'OTPCertificate'` record, reusing
  `decode_cert`). Loads lazily on first call and caches the raw DERs
  process-wide; the record list is rebuilt per call (no cross-call in-VM heap
  reference). `cacerts_load/0` reloads from the platform default paths;
  `cacerts_load/1` from an explicit `[file:filename_all()]` list (the testable
  seam); both return `ok | {error, Reason}` and refresh the cache.
  `cacerts_clear/0 -> boolean()` drops the cache (`true` if one existed). On
  Linux the search order mirrors `pubkey_os_cacerts:linux_paths/0`
  (`/etc/ssl/certs/ca-certificates.crt` first, then the RHEL/SUSE/Alpine
  variants, then the `/etc/ssl/certs` directory). The order matches OTP's
  `decode_result/1` foldl-prepend (reverse-of-bundle). Verified differentially
  vs OTP 29.0.1: same count (120 on the dev host's real store; 2 on the
  committed fixture), same `#cert{}` shape, same reverse ordering. This is the
  surface `ssl`'s `{cacerts, public_key:cacerts_get()}` (and the OTP-25
  `verify_peer` default) depends on; the `dreamvm-bif-ssl` client/listen paths
  read the `#cert{}` record's `der` field directly. Non-Linux OS stores
  (Windows cert store, macOS keychain) are an honest `{error, {enotsup, _}}`
  from `cacerts_load/0` -- promote per consumer. OTP reference:
  `lib/public_key/src/pubkey_os_cacerts.erl`, `lib/public_key/src/public_key.erl`.

### OTP record shapes

Shapes match OTP's ASN.1-generated records:
- `public_key.hrl`: RSAPublicKey, RSAPrivateKey record field names.
- `OTP-PKIX.asn1`: OTPCertificate / OTPTBSCertificate structure.
- Validity times render as the ORIGINAL ASN.1 time string in
  `{utcTime | generalTime, TimeStr-charlist}` form (e.g.
  `{utcTime, "260620014915Z"}`), byte-exact with OTP's plain
  `der_decode('Certificate', _)` -- NOT a normalised timestamp. (An earlier
  `decode_cert` produced a POSIX-decimal `{generalTime, Binary}`; that path was
  replaced by the byte-faithful `time_choice_term` and the note here is no
  longer applicable.)

### Known deviations from OTP for the `:public_key` surface

- **Extension value encoding.** The plain `der_decode('Certificate' |
  'OTPCertificate', _)` returns extension values as raw DER bytes in
  `{'Extension', OidTuple, Critical, <<DerBytes>>}` -- byte-exact with OTP's bare
  ASN.1 decode, which does NOT deep-decode extension values either. The
  typed-record form (`#'BasicConstraints'{}`, `[dNSName, ...]`, ...) is produced
  only by `pkix_decode_cert(_, otp)`, a separate deep-transform surface (see
  Deferred). The earlier wording implied DREAM diverged from OTP on plain
  `der_decode`; it does not.
- **Encrypted PEM entries.** PBES2-encrypted PKCS#8 entries are implemented for
  AES-128-CBC, AES-192-CBC, AES-256-CBC, and DES-EDE3-CBC (PBKDF2-HMAC).
  `pem_entry_decode/2` with the correct password decrypts to the inner RSA/EC
  key record, byte-for-byte matching OTP 29.0.1; a wrong password fails the
  PKCS#7 unpad and errors (no silent garbage). Only legacy **PBES1** (PBKDF1)
  raises honest `notsup` until a consumer drives it.
- **PKCS#7 / OCSP / CRL.** Not in v0.6 scope. Engineering reason: no acceptance
  test consumer; TLS cert verification runs in rustls.
  (PKCS#8 `PrivateKeyInfo` is now implemented; RSA and EC keys unwrap to their
  inner `RSAPrivateKey` / `ECPrivateKey` record shapes, and the Edwards curves
  (ed25519 / ed448) round-trip their `CurvePrivateKey` envelope in both encode
  and decode directions -- the path an `ssh-ed25519` host key relies on.)
- **`pkix_path_validation/3` + the rest of the pkix surface run end-to-end on
  DREAM** as pure-BEAM `public_key.beam` bytecode over this crate's native leaves
  (`crypto:verify/{5,6}`) and `dreamvm-bif-asn1`'s cert decode. Verified
  differentially against OTP 29.0.1 this session on a real ECDSA P-256 chain
  (root -> intermediate -> leaf): `pkix_path_validation` returns `{ok, _}` for a
  valid chain and the exact OTP `{error, {bad_cert, Reason}}` reason atoms
  (`cert_expired`, `invalid_issuer`); `pkix_is_self_signed/1`,
  `pkix_verify/2`, `pkix_issuer_id/2`, `pkix_normalize_name/1`, and
  `pkix_verify_hostname/2` (exact, wildcard, and no-match) all match OTP
  byte-for-byte. The only native leaf gaps that would break a non-standard
  chain remain DSS / ed448 / ML-DSA leaf algorithms (see "The `crypto:verify/5`
  -> `pkix_path_validation/3` chain").

### Tests

Unit tests in `src/pki.rs` (inside `#[cfg(test)] mod tests`). The key ones for
the `:public_key` surface:
- `pem_decode_empty_returns_nil`
- `pem_decode_non_binary_is_badarg`
- `pem_decode_cert_produces_certificate_entry`
- `der_decode_rsa_pub_key_round_trip`
- `der_decode_rsa_priv_key_round_trip`
- `der_decode_cert_returns_otp_cert_record`
- `der_decode_unknown_type_errors`
- `verify_rsa_round_trip`
- `der_decode_private_key_info_rsa_returns_rsa_private_key_record`
- `der_decode_private_key_info_ecdsa_returns_ec_private_key_record`
- `der_decode_ec_private_key_sec1_has_otp_shape`
- `der_decode_certificate_country_name_is_bare_charlist`
  (differential: `countryName` 2.5.4.6 decodes to the bare charlist `"US"` while
  `O`/`CN` keep the `{utf8String, _}` CHOICE -- matching OTP 29.0.1's generated
  decoder for the bare-string attribute OIDs)
- `pem_decode_keeps_ec_parameters_entry`
  (differential: a multi-entry `cert + EC PARAMETERS` PEM yields BOTH entries,
  including `{'EcpkParameters', <<6,8,42,134,72,206,61,3,1,7>>, not_encrypted}`
  -- the rustls-pemfile pass dropped it)
- `der_decode_ecpk_parameters_named_curve` (`{namedCurve, OidTuple}`)
- `der_decode_dh_parameter_shape`
  (`{'DHParameter', Prime, Base, asn1_NOVALUE}` when `privateValueLength` absent)
- `pem_entry_decode_private_key_info_rsa_round_trips`
- `der_decode_private_key_info_malformed_is_badarg`
- `pem_entry_decode_2_no_matching_clause_is_function_clause`
  (5 OTP-probed shapes: already-decoded record, non-tuple, non-atom tag,
  non-binary Der, garbage third field -- all `error:function_clause`)
- `pem_entry_decode_encrypted_rsa_aes256_yields_rsa_private_key`
- `pem_entry_decode_encrypted_rsa_aes128_matches_otp`
  (differential: modulus byte-for-byte vs OTP 29.0.1)
- `pem_entry_decode_encrypted_rsa_aes128_wrong_password_errors`
- `pem_entry_decode_spki_arity_asymmetry_matches_otp`
  (differential: `/1` deep-decodes an RSA SubjectPublicKeyInfo entry to
  `{'RSAPublicKey', N, E}` with N byte-for-byte vs OTP 29.0.1, while `/2`
  returns the raw `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier',
  {1,2,840,113549,1,1,1}, 'NULL'}, KeyDer}` record -- KeyDer byte-for-byte vs
  OTP, and `/1 =/= /2` like OTP. Uses a committed RSA SPKI DER generated against
  OTP 29.0.1; failing-first proven by collapsing the two arities through one
  decoder.)
- `ec_spki_encode_p256_byte_exact_otp` / `_p384_` / `_p521_`
  (differential: EC-public-key SPKI encode -- `pem_entry_encode/2`, the raw-record
  `der_encode/2` round-trip, and `pem_encode/1` -- byte-for-byte vs OTP 29.0.1 for
  P-256/P-384/P-521. Goldens (point + namedCurve OID + SPKI DER + PEM) captured on
  the mise-pinned OTP via `public_key:pem_entry_encode('SubjectPublicKeyInfo',
  {#'ECPoint'{point=Pub}, {namedCurve, OID}})`; failing-first proven by forcing the
  EC arm to `notsup`, the pre-implementation state.)

Test fixtures generated in-process via `rcgen` (PKCS#8 ECDSA key, self-signed cert)
and `rsa::RsaPrivateKey::new` (RSA-2048 key pair), plus one committed RSA
SubjectPublicKeyInfo DER (public material only) generated against OTP 29.0.1 for
the `/1` vs `/2` asymmetry differential. No committed .beam fixtures required --
these are pure Rust BIF unit tests.

### New workspace dependencies

- `x509-parser = "0.18"` (workspace dep, `Cargo.toml`): X.509 DER cert parser.
  Pulls: `der-parser 10.x`, `oid-registry 0.8.x`, `asn1-rs 0.7.x`,
  `nom 7.x`, `time 0.3.x`.
- `rustls-pemfile = "2"` (already in workspace): provides `read_one_from_slice`.

New dev-dep in `dreamvm-bif-crypto/Cargo.toml`:
- `rcgen = "0.13"`: generates test certs in `#[cfg(test)]` without external CA.
- `sha2 = { workspace = true }`: RSA signing digest in verify test.

## Known deviations from OTP

- **Reduction costs are fixed baselines, not proportional to input size.**
  (See v0.4 A2 section above.)
- **`crypto_update/2` is mutating, not functional.** OTP's NIF destructively updates
  the cipher state resource. DREAM mirrors this. Fixed-length `hash_update/2` is
  copy-on-update for functional BEAM semantics; cipher `crypto_update/2` is not.
- **Block modes emit the block-aligned prefix; stream modes are byte-streams
  (no-padding path only).** OTP pads via `crypto_final/1` with PKCS7 if
  `{padding, pkcs_padding}` is set. DREAM wires only the no-padding path:
  `crypto_final/1` returns `<<>>`, and a padding-bearing `{padding, _}` option
  raises `error:notsup` (fail loud rather than silently drop the option).
  Unaligned input is NOT an error -- it matches OpenSSL EVP with padding
  disabled: block modes (CBC/ECB/3DES-CBC) emit whole blocks only, and stream
  modes (CFB8/CFB128/OFB/CTR) accept any length as a byte-stream, carrying the
  keystream offset across `crypto_update/2` calls. Probed live against OTP
  29.0.1; pinned in `tests/aes_unaligned_oracle.rs`. (An earlier DREAM version
  raised `error:badarg` on any non-block-aligned input to CBC/ECB/3DES-CBC/
  CFB128/OFB -- a BEAM-compat divergence, since normal byte-granular CFB/OFB use
  and OTP's no-padding block prefix both hit it; now fixed.) The block modes
  buffer a sub-block remainder **across** `crypto_update/2` calls the OpenSSL
  way: a partial block is held on the cipher state and prepended to the next
  update, so a caller that splits a stream on non-block boundaries gets the same
  bytes as one `crypto_one_time` over the concatenation (see
  "Streaming `crypto_update/2` partial-block buffering" below). `crypto_final/1`
  on a state with a dangling partial block drops it and returns `<<>>` (probed
  live -- OpenSSL discards the remainder when padding is off).
  `crypto_one_time` is a single call: it emits the block-aligned prefix and
  drops any sub-block tail (`<<>>` for a sub-block-only input), unchanged.
- **ChaCha20-Poly1305 nonce is 12 bytes.** OTP maps it the same way; any non-12-byte
  IV raises `error:badarg`.
- **ECDSA signatures are DER-encoded.** OTP's `pkey_sign_nif` returns DER (the same
  format used by `public_key:sign/3` and OpenSSL's EVP_DigestSign). DREAM does the same.

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via the hand-rolled `BifTable`
  (mirrors `dreamvm-bif-lists`/`-maps`); MFA lookup is a `HashMap` hit at VM
  startup, then a function-pointer call per invocation.
- **Reduction costs are fixed baselines, not proportional to input size.** Each
  BIF charges a flat reduction cost (`dispatch.rs` `CRYPTO_*_COST`) sized to its
  class: hashes/MACs ~10-20, cipher init/update ~10-15, RSA/ECDSA sign/verify
  ~80-100, `generate_key` ~200. The real wall time of RSA-2048 key generation
  and public-key operations dominates the reduction count regardless; making the
  costs proportional to input size is deferred to a perf-bar measurement.
- **Cryptographic primitives** delegate to `ring` and the RustCrypto crates
  (`sha2`, `sha3`, `aes-gcm`, `rsa`, `p256`, `p384`, ...), which carry their own
  optimised implementations; DREAM adds only term marshalling around them.
- **Benchmarks**: no crypto-specific criterion harness yet; the residual is a
  perf-bar item shared with the rest of the BIF surface.

## Test strategy

- **Differential oracle (ADR 0008)**: `tests/oracles/crypto_oracle.toml` is a
  generated known-answer set covering `hash/2`, `hash_xof/3`, and `mac/4`.
  `cargo xtask gen-crypto-oracle` is a full regenerator: it drives every entry
  through live `erl` (`crypto:hash/mac/hash_xof`) and authors each `expected_hex`
  from OTP's actual digest / MAC, with one `curated` carve-out
  (`hash_notsup_unknown_atom` pins DREAM's `error:notsup` for an unknown
  algorithm atom where OTP raises `error:badarg`). The aggregate
  `gen-all-oracles` sweep runs it in verify-only mode (regenerate-in-memory +
  byte-compare, never write). `tests/oracle.rs` dispatches each entry through
  `BifTable` and asserts DREAM matches the OTP-verified bytes byte-for-byte.
- **Known-answer / round-trip integration tests** cover the BIFs whose output is
  key-dependent or non-deterministic and so cannot live in a static
  value-comparison oracle: cipher (CBC/CTR streaming vs one-shot, state reuse
  across `crypto_final`, AEAD + padding-bearing modes rejected in the streaming
  init path), AEAD one-shot (`crypto_one_time_aead` round-trip + tampered-tag
  `decrypt_error`),
  public-key (RSA + ECDSA sign/verify round-trips, the `{digest, Bin}`
  pre-hashed form, OAEP/PKCS1 encrypt/decrypt round-trips), `generate_key`
  (key-shape + re-derivation), `exor` (XOR identity + iodata flattening), and
  `pbkdf2_hmac` (RFC 6070 vectors). These are deterministic per-key and assert
  cross-form OTP invariants (e.g. a `{digest, H}` signature verifies against the
  plaintext message).
- **`tests/pkix_verify_chain.rs`** pins the `crypto:verify/5` leaf that
  `public_key:pkix_path_validation/3` drives: a matrix of OTP-29.0.1-generated
  ECDSA vectors covering `{sha, sha224, sha256, sha384, sha512} x {secp256r1,
  secp384r1}` (the digest-curve independence the chain requires), plus a
  tampered-signature `false` case and a malformed-point `badarg` case. The
  matrix is red against the pre-fix digest-curve-coupled `ecdsa_verify` (which
  raised `notsup` on every non-default pairing).
- **Residual oracle gap**: the value-comparison oracle does not yet carry
  cipher / AEAD / public-key / `pbkdf2` / `generate_key` known-answer vectors
  generated against OTP. Those BIFs are pinned by the round-trip and RFC-vector
  tests above today; extending the committed oracle with OTP-generated
  known-answer vectors for the deterministic subset (cipher, `pbkdf2`, RSA-OAEP
  with fixed keys) is the v0.6-IN residual.

## Runtime stance

Sans-io. Pure computation over binary data. No async, no I/O beyond
`ring::rand::SystemRandom` and `rand::OsRng` (for RSA randomized operations).
Layer-6 crate per ADR 0002.

## Dependencies (v0.6 extended)

- `dreamvm-term` (path dep) -- `Term`, `Repr`, `ResourceRef`, `ErasedResource`.
- `dreamvm-error` (path dep) -- `Exception`.
- `dreamvm-bif-traits` (path dep) -- `BifRef`, `BifResolver`.
- `dreamvm-resources` (path dep) -- `Resource<T>`.
- `erly-symbols` (workspace dep) -- `Atom`.
- `ring` (workspace dep, `"0.17"`) -- SHA-1/256/512, CSPRNG, HMAC-SHA1.
- `sha2` (workspace dep, `"0.10"`, `features = ["oid"]`) -- SHA-2 family + RSA binding.
- `sha3` (workspace dep, `"0.10"`) -- SHA3 family, SHAKE128/256.
- `sha1` (workspace dep, `"0.10"`, `features = ["oid"]`) -- SHA-1 for RSA PKCS1v1.5.
- `ripemd` (workspace dep, `"0.1"`) -- RIPEMD-160.
- `sm3` (workspace dep, `"0.4"`) -- SM3 (GM/T 0004-2012).
- `hmac` (workspace dep, `"0.12"`) -- HMAC over any digest 0.10 hash.
- `digest` (workspace dep, `"0.10"`) -- `Digest` trait for uniform API.
- `blake2` (workspace dep, `"0.10"`) -- BLAKE2b-512, BLAKE2s-256.
- `aes-gcm` (workspace dep, `"0.10"`) -- AES-128/192/256-GCM AEAD.
- `chacha20poly1305` (workspace dep, `"0.10"`) -- ChaCha20-Poly1305 AEAD.
- `aes` (workspace dep, `"0.8"`) -- AES block cipher (cipher 0.4 compatible).
- `ctr` (workspace dep, `"0.9"`) -- AES-CTR stream cipher mode.
- `des` (workspace dep, `"0.8"`) -- single-DES + 3DES block cipher (cipher 0.4);
  backs `des_{cbc,ecb,cfb}`, `des_ede3_{cbc,cfb}`.
- `blowfish` (crate dep, `"0.9"`) -- Blowfish block cipher (cipher 0.4, big-endian
  = OpenSSL); backs `blowfish_{cbc,ecb,cfb64,ofb64}`.
- `sm4` (crate dep, `"0.5"`) -- SM4 block cipher (cipher 0.4); backs
  `sm4_{cbc,ecb,cfb,ofb,ctr}`.
- `rc2` (crate dep, `"0.8"`) -- RC2 block cipher (cipher 0.4, effective key bits
  = key length * 8); backs `rc2_cbc`. All three are direct (non-workspace) deps
  to keep the cipher-0.4 pin local to this crate; the CBC/ECB/CFB/OFB/CTR mode
  loops are hand-rolled in `cipher.rs` (the mode crates jumped to cipher 0.5).
- `poly1305` (workspace dep, `"0.9"`) -- Poly1305 MAC.
- `cmac` (workspace dep, `"0.7"`) -- AES-CMAC.
- `rsa` (workspace dep, `"0.9"`) -- RSA PKCS1v1.5 + OAEP sign/verify/encrypt/decrypt.
- `p256` (workspace dep, `"0.13"`, `features = ["ecdsa"]`) -- ECDSA P-256 sign/verify.
- `p384` (workspace dep, `"0.13"`, `features = ["ecdsa"]`) -- ECDSA P-384 sign/verify.
- `ed25519-dalek` (crate dep, `"2"`) -- Ed25519 sign/verify (`crypto:sign/verify(eddsa,
  none, ...)`). Shares the `curve25519-dalek` backend already pulled by `x25519-dalek`.
  RFC 8032 pure Ed25519: 32-byte key, 64-byte signature, internal SHA-512 over the
  whole message. Verify uses `verify_strict` (rejects non-canonical / small-order).
- `num-bigint` (workspace dep, `"0.4"`) -- `BigUint` for mod_pow and key parsing.
- `num-traits` (workspace dep, `"0.2"`) -- `Zero` trait for mod_pow guard.
- `rand` (workspace dep, `"0.8"`) -- `OsRng` for RSA randomized encrypt/decrypt.
- `md-5` (workspace dep, `"0.10"`) -- MD5 (kept for v0.4 compat; `bif_hash_2` uses it).
- `tiny-keccak` (workspace dep, `"2.0"`, feature `sha3`) -- legacy; sha3 crate primary.
- `rustls-pemfile` (workspace dep, `"2"`) -- PEM section parsing for `public_key:pem_decode/1`.
- `x509-parser` (workspace dep, `"0.18"`) -- X.509 DER cert parsing for `public_key:der_decode/2`.
