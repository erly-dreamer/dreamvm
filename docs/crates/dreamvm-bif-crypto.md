# dreamvm-bif-crypto

Layer: 6 (`crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-crypto` implements the native leaves behind OTP's `crypto` and
`public_key` modules. It covers hashing and MACs, random data, symmetric and
AEAD ciphers, key derivation, public-key operations, post-quantum algorithms,
PEM/DER handling, and certificate helpers.

The crate matches the module/function/arity contracts exposed by the OTP 29
release pinned in `mise.toml`. Pure BEAM code in `crypto.beam` and
`public_key.beam` remains part of the implementation; this crate supplies the
operations those modules normally delegate to OpenSSL NIFs.

## Dispatch

The ordinary default uses the selected lexical native provider. It registers
the private streaming leaves behind
`crypto.beam`'s `hash_init_nif/1`, `hash_update_nif/2`, `hash_final_nif/1`,
and `hash_final_xof_nif/2` stubs through lexical macro inventory. The public
streaming MFAs remain BEAM wrappers. Fitting hash-state returns construct their
magic-reference shell through the common YoungCursor and the VM's existing
resource identity registry. Capacity refusal retains the completed state for
the ordinary prepared-build fallback; no hash work replays. The old private callback table and its
raw-term exception construction have been deleted.

The selected composition also registers `hash_equals_nif/2`,
`do_exor/2`, `strong_rand_bytes_nif/1`, `strong_rand_range_nif/1`, and
`rand_uniform_nif/2`, which OTP's ordinary `crypto.beam` wrappers invoke. The
selected hash comparison accepts only whole binaries,
raises `badarg` for a size mismatch, and compares every byte before returning
its boolean result. The selected XOR leaf receives flattened, bounded chunks
from OTP's `exor/2` wrapper, checks equal lengths, and returns their bytewise
XOR. Retired raw public callbacks do not shadow the OTP wrappers.

The selected random-byte leaf accepts unsigned byte counts through `INT_MAX`,
as OTP's `rand.c` does. It returns `false` if allocation or the entropy source
fails, letting `crypto.beam:strong_rand_bytes/1` raise `low_entropy`. Invalid
counts raise `badarg` from the private leaf. Existing real BEAM crypto probes
exercise the public wrapper and result length.

The selected range leaf samples an unsigned binary bound and returns a minimal
binary representation. The public `strong_rand_range/1` wrapper converts that
result to an integer for integer input and distinguishes `badarg` for a zero
range from `low_entropy` for random failure. The selected uniform leaf accepts
OTP's unsigned mpint binaries, emits an mpint result, and raises `badarg` for
invalid bounds or provider failure. OTP's `rand_uniform/2` wrapper owns signed
integer normalization and binary sign extension. The retired raw public random
callbacks no longer bypass those wrappers.

OTP's public `crypto:sign/4,5` and `crypto:verify/5,6` remain in
`crypto.beam`. The selected lexical providers register the shared private
`pkey_sign_nif/5` and `pkey_verify_nif/6` leaves. One normalized key and
digest parser dispatches RSA, ECDSA, EdDSA, DSS, and ML-DSA after the BEAM
wrapper has converted key integers and curve names. The old raw public
callbacks and their duplicate signature implementation are removed. The
separate `pkey_sign_heavy_nif/5` belongs to OTP's SLH-DSA path and is outside
this ordinary signer. The default backend returns `notsup` for DSS, Ed448,
exotic ECDSA curves, and RSA X9.31 because it has no pure-Rust provider for
those algorithms. With `c-openssl`, typed byte and boolean adapters execute
their sign/verify leaves. The selected key-generation and agreement leaves do
not yet expose DSS, Ed448, or exotic EC curves, so `supports(public_keys)` and
`supports(curves)` withhold those incomplete families even in an OpenSSL build.
X9.31 is listed in `supports(rsa_opts)` only with OpenSSL, where selected
sign/verify execute it. A prehashed digest with the wrong length raises the
structured `pkey.c` private-NIF reason used by OTP's wrapper. The remaining
native EEP-54 failure cases still need exact reason parity.

OTP's public `public_encrypt/4`, `private_decrypt/4`, `private_encrypt/4`,
and `public_decrypt/4` remain in `crypto.beam`. Their shared private
`pkey_crypt_nif/6` leaf reads the wrapper-normalized binary input and RSA key,
the option list, and the two literal-`true` direction flags. The selected RSA
owner handles PKCS#1, OAEP, and unpadded operations without a second raw
public callback. The deterministic private-encrypt ciphertext from pinned OTP
is retained in the selected owner test; the real BEAM
`crypto_negative_key_integer` and `crypto_wrapper_taxonomy` fixtures cover
wrapper normalization and the common structured bad-algorithm error. The
selected OAEP path uses the pinned EVP binary-label contract, including bytes
outside UTF-8. The `signature_md` option performs PKCS#1 DigestInfo insertion
and recovery, with the pinned OpenSSL rejection for incompatible directions.
RSA private keys retain OTP's exact three-part or eight-part list shape. The
three-part form uses a blinded direct exponent without factoring the modulus;
the eight-part form uses every supplied CRT field. The private X9.31 crypt
mode accepts OTP's supported signature digests and preserves its complement
selection, while incompatible directions and digests raise the pinned `pkey.c`
reason.
The selected owner tests cover binary OAEP labels and the deterministic
DigestInfo bytes. The raw direct-table `supports` and crypt tests are retired;
the real BEAM fixture exercises the public wrapper. Additional provider-error
EEP-54 branches remain to be matched exactly.

The selected sign/verify owner preserves the pinned `pkey.c` structured
failures for unknown algorithms, malformed digest tuples, and unsupported
digest names. Native C errors without an argument use `-1` in their metadata,
which the OTP wrapper remaps to an undefined public argument ordinal.

The selected `hash_info/1` and `cipher_info_nif/1` leaves publish the pinned
algorithm metadata maps. OTP registers `hash_info/1` as a NIF, replacing its
BEAM body even though that body calls an unregistered `hash_info_nif/1` stub.
The public `cipher_info/1` remains a BEAM wrapper and owns alias fallback after
its private leaf raises `badarg`. The old raw public metadata callbacks are
removed. The real BEAM metadata differential compares every advertised hash
and cipher against the pinned OTP runtime.

OTP also implements `crypto:bytes_to_integer/1` entirely in BEAM through
`bin_to_int/1`. No native callback is registered for it; this preserves OTP's
binary conversion, `undefined` clause, and `function_clause` frame directly.

`crypto:info_fips/0` is an OTP NIF stub. The selected lexical provider returns
`not_supported`, matching OTP's `fips.c` result without `FIPS_SUPPORT`, since
DREAM has no FIPS provider.

The ordinary private leaves register through the workspace `#[bif]` lexical
inventory. Typed resource and host-result helpers serve that same boundary.
The owning-term callback registry, inverse provider modules and crate ownership
selector are deleted. New behavior belongs in the owning module, with no
alternate callback authority.

`crypto:on_load/0` is handled at the code-loading boundary. DREAM must report
its native crypto library as already loaded so OTP commits `crypto.beam`
instead of rolling the module back after its `load_nif/2` call.

## Surface organization

The source is split by cryptographic contract:

- `hash`, `streaming`, `mac`, and `hash_equals` provide fixed and
  extendable-output digest backends, selected hash NIFs, HMAC/CMAC/Poly1305,
  and constant-time comparison;
- `cipher` implements streaming and one-shot block, stream, and AEAD ciphers;
- `rand_selected`, `pbkdf2`, and `exor` implement random NIF leaves, PBKDF2,
  and XOR;
- `mod_exp_selected` implements OTP's private `mod_exp_nif/4`; the
  `crypto.beam:mod_pow/3` wrapper converts integers and owns its return shape;
- `rsa_crypt_selected`, `pkey_selected`, and `generate_key` implement RSA,
  ECDSA/ECDH, Edwards and Montgomery curves, DSA where a backend is
  available, and modular arithmetic. SRP still lacks a selected producer;
- `mlkem` supplies the private `encapsulate_key_nif/2` and
  `decapsulate_key_nif/3` leaves behind OTP's public `crypto.beam` wrappers;
  `mldsa` implements the FIPS 204 family;
- `pki_selected` supplies a typed deep certificate value. OCSP staple
  validation runs through standard OTP BEAM modules (`public_key`,
  `pubkey_ocsp`, and `ssl`) on top of `asn1rt_nif` and `crypto` BIFs.
  OTP's `public_key` and
  `pubkey_pem` BEAM modules own DER and PEM encoding and decoding, including
  password handling and SPKI deep decoding; no native DER or PEM callback is
  registered in the selected runtime;
- `supports` provides the private algorithm-list NIFs called by OTP
  `crypto.beam:supports/0,1`; `info` describes executable algorithms;
- `info_fips` reports the absence of a FIPS provider and handles OTP's
  private FIPS mode setter: enabling returns `false`, disabling returns
  `true`, and non-Boolean input raises `badarg`;
- `backend` is the optional OpenSSL seam for algorithms without a mature
  pure-Rust implementation.

Keep the private algorithm lists, accepted option parser, and backend
implementation in lockstep. OTP's BEAM wrapper owns category dispatch and
adds the generic AES cipher aliases to the provider list. Advertising an
algorithm that later returns `notsup` is a compatibility bug.

Metadata follows the same authority: every hash and cipher returned by
`supports/1` has a pinned-OTP-compatible `hash_info/1` or `cipher_info/1` map.
This includes SHA-512 truncations, SHAKE, BLAKE2, the legacy cipher families,
and SM4 block, stream, and AEAD modes. The default and `c-openssl` builds
advertise the same hash and cipher sets, so the optional backend does not add
metadata-only capabilities. A generated real-BEAM differential enumerates the
advertised lists on each runtime and compares every sorted `{Algorithm, Map}`
row to OTP 29.0.5.

The generic `aes_ofb` length-alias is the one cipher surface here that *exceeds*
the pinned OTP: OTP 29.0.5 provides only the keyed `aes_{128,192,256}_ofb` forms
and rejects `aes_ofb` at its provider lookup. It is a DREAM extension gated
behind the `dream_extensions` capability (ADR 0037): a default VM omits it from
`supports(ciphers)` and rejects it from `crypto_one_time` / `crypto_init` with
OTP's exact `{badarg,{"api_ng.c",244},"Unknown cipher"}`, and only a VM
constructed with the capability advertises and resolves it. The read path is
`crate::extensions::dream_extensions_enabled` over the per-VM `VmSettings` flag;
see `tests/aes_ofb_dream_extension.rs` for the OTP-faithful default differential
and the enabled-path KAT.

## Backends and features

The default build uses `ring` and RustCrypto crates. It contains no crate-local
unsafe code. Algorithms are selected by the OTP atom and option shapes, not by
Rust-specific enums exposed to BEAM callers.

The default-off `c-openssl` feature adds a safe-wrapper OpenSSL backend for
DSS/DSA, Ed448, and the brainpool and binary elliptic-curve families. The seam
is additive: default builds retain pure-Rust behavior, while feature builds add
only algorithms that otherwise have no backend. ADR 0026 records this choice.

Backend availability is not permission to drift from the pinned OTP build.
Argument validation order, error class, encoded key shape, signature format,
and `supports` output remain part of the compatibility contract.

## Hashes, MACs, and key derivation

One-shot and streaming hashes cover the digest and SHAKE families advertised by
the pinned runtime. `hash_update/2` returns a new state resource rather than
mutating its input. This preserves BEAM value semantics while keeping the
underlying accumulator opaque.

Common fixed-length accumulators stay inline in a bounded hash-state enum;
SHA-512, SHA-3, BLAKE2b and SHAKE contexts use boxed variants. SHA-1 uses the
existing RustCrypto implementation so its inline accumulator fits that bound.
Hash update and one-shot calls read their argument pair under one owner loan,
validating the state or algorithm before inspecting data. Default digests use
stack bytes and the selected inline-binary writer rather than a temporary
payload vector.

Fixed-length digest contexts also reach OTP's XOF finalizers. DREAM accepts the
exact digest width and refuses over-length output rather than reproduce pinned
OTP's uninitialized-memory exposure. The streaming private-NIF boundary
preserves OTP's structured low-level provider failure below the digest width
and uses the same failure for that deliberate safe refusal. The upstream bug
and its one-shot and streaming forms are recorded in the
[upstream issue register](../process/upstream-issues.md#otp-crypto-hash-xof-uninitialized-tail).

Cipher states differ: `crypto_update/2` mutates the resource in place, matching
OTP's stateful NIF contract. Code must not assume all crypto resources share one
update model.

OTP's public `crypto:generate_key/{2,3}` and `crypto:compute_key/4` remain in
`crypto.beam`. DREAM supplies their private RSA, DH, EC, and EVP NIF leaves.
The RSA leaf keeps the bounded worker and cancellation path and returns the
private component list for the BEAM wrapper to split. DH and EC agreement
return the same binary shape as their pinned OTP NIFs. The selected owner
tests retain pinned P-256 and X448 public-key and shared-secret vectors.

Exact EEP-54 errors for these leaves need the selected error-installer work
described below. The optional `c-openssl` EC and Ed448 paths also need a
selected typed backend adapter before that feature reaches parity; the
default selected leaves return `notsup` for those curves.

OTP's public `crypto:mac/4` remains in `crypto.beam`. Its wrapper converts the
key from iodata to a binary and resolves cipher aliases before calling DREAM's
private `mac_nif/4` leaf. The leaf accepts nested iodata text, computes HMAC,
CMAC, or Poly1305, and moves text above 20,000 bytes to the bounded worker
pool, matching OTP's direct and dirty CPU split. Pinned OTP MAC byte vectors
remain in the owner tests. The real-BEAM `dreamvm` `pubkey_crypto_diff`
fixture covers public HMAC calls through `crypto.beam`.

Exact EEP-54 MAC error reasons still need the same selected error-installer
extension described for PBKDF2 below. The pinned `lib/crypto/c_src/mac.c`
uses indexed `EXCP_BADARG_N`, `EXCP_NOTSUP_N`, and `EXCP_ERROR` messages;
the selected `NativeCall` and resume recipe currently emit bare reason atoms.

OTP's public `crypto:pbkdf2_hmac/5` stays in `crypto.beam`; DREAM provides its
private `pbkdf2_hmac_nif/5` leaf. It accepts the narrower SHA-1/SHA-2 digest
set OTP marks eligible.
Its password and salt arguments are binaries, not arbitrary iodata. Public API
atoms also follow OTP exactly: SHA-1 is named `sha`; the atom `sha1` is not a
public alias. OTP runs requests through 100 iterations and 64 output bytes
directly, then moves larger work to a dirty CPU scheduler. DREAM uses the same
threshold with its bounded blocking-trap pool. The worker fills one output
allocation through RustCrypto's PBKDF2 implementation, and the resumed process
constructs the BEAM binary; no digest-sized heap allocation occurs per round.

The selected leaf preserves OTP's validation order and EEP-54 indexed error
reasons from `lib/crypto/c_src/pbkdf2_hmac.c`. Direct invalid arguments and
worker-side low-level failures install the source location, argument number,
and diagnostic message under the destination owner. A real BEAM fixture
compares these public exception reasons with pinned OTP.

`hash_equals/2` delegates through OTP's private `hash_equals_nif/2` stub. The
selected leaf requires equal-length binaries and compares the full payload
without an early content-dependent exit. A length mismatch is `badarg`, not
`false`.

## Symmetric ciphers

The cipher module implements OTP's streaming `crypto_init` / `crypto_update` /
`crypto_final` protocol and its one-shot cipher and AEAD calls. Block modes keep
a partial block between streaming updates. Stream modes retain their keystream
offset. AEAD is one-shot, as in OTP.

The selected private streaming leaves keep the cipher engine in a typed
resource and inspect iodata and options through resident term references.
Update and finalization calculate on a private state copy, then commit the
new state only after the selected result installs. The selected one-shot leaf
reuses that engine and keeps its result under the destination owner. Exact
native error metadata and streaming-update dirty work remain before final
parity. One-shot cipher input above 20,000 bytes runs on a bounded host worker
and installs its binary or exception only on the resumed destination owner,
following OTP's direct versus dirty CPU split.

Private matched experiments do not change this public contract.
`borrow-direct-binary-data` varies only bounded whole-binary input ownership
for MAC, cipher update and one-shot cipher calls. It preserves the iodata
class gate, argument/error order, tentative state and accepted-result commit;
nested or large inputs retain their owned aggregate and dirty-worker custody.
Extra classification and repeated source projection, including alignment
fallbacks, require measured source and refusal controls.
`chacha-full-tag-decrypt` separately varies complete-tag ChaCha decryption
through the existing vetted primitive, within its complete counter/length
domain. Truncated tags, encryption and out-of-domain inputs keep the original
path. Neither feature changes the crate's API or ownership scope.

The selected AEAD leaves own the AES and SM4 GCM and CCM families and
ChaCha20-Poly1305 in typed state. They construct ciphertext and tags under the
destination owner and discard plaintext when authentication fails. The raw
cipher module and its owning-term callbacks are deleted; ordinary crypto
has one cipher engine authority.

Standard-nonce AES-128/256-GCM with a complete tag uses ring's separate-tag
operations. Encryption and decryption reserve exactly the data length, and
failed authentication discards the private plaintext buffer. Each thread
retains at most one stateless expanded ring key. Replacement and thread exit
zeroize its stored key bytes through `zeroize`; ring owns the opaque expanded
schedule and exposes no schedule-zeroization operation. The cache retains no
nonce, authentication result or process-owned value. Stateful
`aead_cipher_init_nif/4` resources pre-expand their complete-tag AES-128/256-GCM
or ChaCha20-Poly1305 `ring` key schedule on the resource itself, sealing in
place with an appended tag in one exact allocation without touching the
thread-local one-shot cache, and zeroize the retained raw key bytes on close or
drop.

Aliases such as `aes_cbc`, `aes_ctr`, and `aes_gcm` resolve from key length.
Authenticated decryption returns the same failure value or exception shape as
the corresponding OTP call; it must never release unauthenticated plaintext.
AEAD covers AES-GCM, AES-CCM, SM4-GCM, SM4-CCM, and ChaCha20-Poly1305. SM4
uses the same generic 128-bit-block GCM and CCM constructions as AES, backed by
RustCrypto's SM4 primitive. `supports/1` and `cipher_info/1` report both modes.

Block-cipher finalization supports OTP's `none`, `pkcs_padding`, `zero`, and
`random` options. Omitting the padding option silently discards an incomplete
last block, while explicit `none` reports an error. PKCS padding is removed on
decryption; zero and random padding remain in the decrypted output, matching
OTP's contract.

`crypto_get_data/1` reports the state's input byte count, direction, padding
type, and most recently calculated padding size. The initial padding size is
`-1`, matching the native OTP resource rather than the prose in OTP's API
reference. `crypto_final/1` does not consume a state: stream and PKCS encryption
states can continue, an unfilled `none` state can accept the bytes needed to
complete its block, and repeated final calls follow the selected padding mode.
Stateful failures carry the public wrapper's EEP-54 argument metadata as well
as the native `api_ng.c` reason tuple.

## Public-key and post-quantum operations

RSA operations cover PKCS#1, PSS, OAEP, and raw modular forms where OTP exposes
them. ECDSA signatures use DER encoding. Curve keys retain OTP's binary and
record shapes. Ed25519, X25519, ML-KEM, and ML-DSA use mature Rust
implementations in the default build; the optional backend fills the exotic
families named above.

`eddh` (the OTP-29 name for Edwards-curve Diffie-Hellman) is backed for x25519
and x448 in the default build. DREAM routes both curves through the same RFC
7748 primitives as `ecdh`: x25519-dalek and the pure-Rust `x448` crate. The
results are byte-identical to OTP and the `eddh` and `ecdh` names interoperate
over the corresponding curve.

Public-key output is often randomized. Tests compare deterministic known-answer
vectors where possible and otherwise cross-verify OTP-generated signatures,
ciphertexts, shared secrets, and key records in both directions.

OTP key integers may arrive as integer terms or big-endian binaries.
The BEAM wrapper normalizes integer-headed RSA key lists to binaries before
the private crypt and sign NIFs run. The selected leaves decode those binary
components directly into the backend's bignum type. For negative integers,
DREAM follows OTP's Erlang wrapper: it emits the minimal signed
two's-complement octets (`-1` is
`<<255>>`, `-128` is `<<128>>`, and `-129` is `<<255,127>>`) before the native
backend interprets those octets as an unsigned magnitude. RSA, DSS, and DH
component lists also preserve OTP's wrapper validation order: an integer first
member converts the entire list and a later non-integer raises `badarith`, while
a binary-headed mixed list reaches the backend and raises `badarg`.

OTP keeps DH, EC, Edwards-curve, and provider-backed fixed-size key generation
on the ordinary scheduler, so DREAM does too. RSA is different: finding two
large primes has no useful fixed time bound, and OTP always schedules that NIF
as dirty CPU work. DREAM parks the calling process and admits RSA generation to
the shared bounded blocking-worker pool. The worker owns the random prime
search and returns detached key-component bytes; only the resumed process
constructs the BEAM lists and tuple. RustCrypto does not expose OTP/OpenSSL's
mid-search interrupt callback, so DREAM checks cancellation immediately before
and after the primitive and bounds abandoned concurrency through worker
admission rather than maintaining a custom prime generator.

On the pinned OpenSSL 3 build, invalid RSA generation parameters that pass the
wrapper raise a structured native reason beginning with `error`; they do not
take the legacy wrapper branch that translates a returned `error` value to
`computation_failed`. DREAM follows the crate-wide native-error convention and
raises bare `error` for that first reason atom. A successful key always includes
all eight OpenSSL-compatible private components, including the nonzero
coefficient `q^-1 mod p`; missing CRT data fails the operation instead of
publishing a shorter key.

OTP also keeps `mod_exp_nif`, RSA public/private encryption, verification, and
ordinary signing on its normal scheduler. Its separate dirty-CPU signing entry
is selected only for the SLH-DSA variants in the pinned release. DREAM preserves
that scheduling-class split rather than adding worker handoff to every
public-key call. The default Rust RSA public-key constructor caps the modulus at
4096 bits and the public exponent below 2^33; default EC and EdDSA operations
use fixed-width curves. Ciphertext and padded-message sizes are consequently
bounded by the selected key on those common paths.

This scheduling decision is separate from proportional reduction accounting.
`mod_pow/3`, plaintext hashing before a signature, optional OpenSSL domain
parameters, and private RSA components can still scale with caller-owned input.
They retain baseline descriptor costs because OTP does not apply a matching
proportional charge or continuation. A charge applied after a synchronous
primitive would not preempt it. Those variable-work families remain candidates
for the wider evidence-led cost and continuation audit, not grounds for moving
ordinary 2048- or 4096-bit operations to a blocking pool.

The pure-Rust RSA backend has one additional implementation cost for a
three-component private key `[E, N, D]`: it deterministically recovers `P` and
`Q` so it can validate and blind private operations. This is bounded factor
recovery from known exponents, not random prime generation. Supplying OTP's
five- or eight-component private-key form avoids that reconstruction. Keep this
case visible in the same cost audit; do not classify every RSA sign or decrypt
as dirty work because of it.

The same source-level rule applies to the post-quantum families. OTP registers
ML-KEM key generation, encapsulation, and decapsulation as ordinary NIFs, with
no internal rescheduling threshold. ML-DSA key generation, signing, and
verification are ordinary too: OTP's `is_heavy/1` selects only SLH-DSA signing,
and verification has no heavy entry. DREAM therefore keeps fixed-width
post-quantum key decoding and every supported FIPS 203/204 primitive direct.
These calls do not reserve blocking-pool capacity and cannot be cooperatively
cancelled in the middle of a primitive; their descriptor costs are baseline
charges rather than continuations. This remains true with `c-openssl`, because
that additive feature does not replace the ML-KEM or ML-DSA RustCrypto
backends. Revisit the choice if the pinned OTP entry flags or heavy-algorithm
table changes, not merely because the algorithms use lattice arithmetic.

The selected ML-KEM leaves consume OTP's raw encapsulation key, expanded
decapsulation key, and ciphertext encodings. The pinned OTP byte vectors now
live beside the selected owner in `src/mlkem_kat_vectors.rs`; fixed
decapsulation inputs check exact shared-secret bytes and OTP public keys check
encapsulation round trips. The public `encapsulate_key/2` and
`decapsulate_key/3` callbacks are owned by `crypto.beam`. The native failure
branches currently return the error class without OTP's structured EEP-54
reason details from `evp.c` and `pkey.c`; exact invalid-input error parity
remains an acceptance gap for the cross-layer exception installer.

SRP lacks a selected private producer. The removed inverse public callbacks
are not an executable capability even in `c-openssl` builds. Capability discovery
withholds SRP. A future producer must preserve OTP's SRP-3, SRP-6 and SRP-6a
parameter contracts and constant-time modular exponentiation requirement;
retaining backend arithmetic helpers alone does not complete that surface.

SLH-DSA is not implemented yet because neither the safe OpenSSL wrapper nor a
stable pure-Rust crate exposes the complete pinned surface. That external
dependency gate is tracked explicitly in the backlog.

## PEM, DER, certificates, and CA stores

OTP's `public_key.beam` owns `der_decode/2` and `der_encode/2`. Those functions
use its generated ASN.1 modules and transformation code; the selected runtime
does not override them. The selected certificate helper parses DER into a
private typed result and renders the deep `'OTPCertificate'` value directly
to host ETF. The record tag, arity, field order, sentinel atoms, time strings,
OIDs, and raw extension values remain available to callers. OTP's BEAM modules
also own PEM handling and higher-level path validation.

The pinned OTP `public_key.beam` owns `sign/3,4` and `verify/4,5`. Its clauses
normalize key records, preserve DSA compatibility, accept external signing
callbacks, and return `false` for a nonbinary signature. They call the
`crypto.beam` signing and verification paths when native work is needed. This
crate does not register raw callbacks for those `public_key` wrappers.

The pinned OTP `public_key.beam` owns `cacerts_get/0`, `cacerts_load/0,1`,
and `cacerts_clear/0`. Those functions delegate to `pubkey_os_cacerts.beam`;
this crate does not register native callbacks for them. Its old raw callback
and separate certificate cache duplicated the BEAM trust-store authority.

The certificate DER walker produces a private, certificate-domain result.
That result names the OTP certificate records, algorithm parameter choices,
distinguished-name string choices, public-key forms, and extension forms this
crate implements. Its selected host renderer does not create a detached VM
term on a host worker.

## Error semantics

Unknown algorithms, unsupported algorithms, malformed keys, invalid options,
authentication failure, and unavailable backends do not all use the same OTP
error. Preserve the pinned runtime's distinction between `badarg`, `notsup`, a
boolean result, the atom `error`, and structured tuples.

BEAM integers are one semantic type even though DREAM stores small values and
bignums differently. Crypto range operations accept any mixture of those
representations without narrowing. OTP's `crypto.beam:bytes_to_integer/1`
preserves the `undefined` sentinel for optional key material without a native
callback.

Tests that merely assert "some error" are not enough for this crate. The class,
reason, and validation order can be application-visible, especially when OTP
wrappers catch one shape and let another escape.

The public wrapper differential also pins the top stack MFA. Unknown one-shot
ciphers and AEAD ciphers retain OTP's structured native reasons; unknown key
families and EdDH/EdDSA curves retain wrapper `function_clause`; invalid ECDH
curves retain the provider's distinct generate/compute errors. Public-key
sign/verify and RSA crypt directions preserve `pkey.c` algorithm/digest
reasons, while `supports/1` and OTP's `bytes_to_integer/1` preserve their
wrapper `function_clause`. `strong_rand_bytes/1` rejects values above
`INT_MAX` before allocation, as OTP's native leaf does. The OTP wrapper owns
the `low_entropy` translation when the native leaf returns `false`.

## Safety and runtime behavior

Most bounded crypto work is synchronous CPU work. RSA key generation and PBKDF2
requests above OTP's direct-call threshold use the shared blocking-trap seam
because OTP explicitly schedules them. The crate does not own an async runtime.
Operations OTP keeps direct, including ML-KEM and ML-DSA, retain
ordinary-scheduler semantics;
their directness and baseline reduction charges are pinned by scheduler-class
tests so a future change is deliberate rather than an inference from perceived
algorithm cost.

Parked RSA generation and PBKDF2 requests own only typed byte results. A
single-use completion recipe constructs each result after the scheduler
rejoins the exact destination process. Low-level failures retain OTP's bare
`error` reason, and cancellation or worker death retains the existing
`rust_panic` exception. The native result boundary does not publish
process-resident words from a worker or retain an alternate owning-term
fallback.

CA-store work executes through OTP's BEAM wrappers and the VM's ordinary
persistent-term authority. Loads read and decode certificates before storing
the result; cache hits return that stored graph without decoding it again.
There is no native CA worker, separate cache transaction, or cache-hit parking
requirement. The real-BEAM VM tests retain load progress, complete cached
results, cancellation, and VM isolation evidence.

The crate forbids unsafe Rust. The optional OpenSSL crate contains its FFI
behind its safe public API. Secret-bearing resources should avoid accidental
debug formatting and unnecessary copies; introducing a new key container also
requires reviewing zeroization behavior.

## Current limitations

- RSA X9.31 signatures are available with `c-openssl`; X9.31 encryption
  remains unsupported, matching the pinned OTP build. Optional DSS, Ed448,
  and exotic EC signing and verification work through typed adapters, but
  selected key generation and agreement do not yet cover those families, so
  capability discovery withholds them.
- SLH-DSA waits on a stable safe backend.
- Reduction costs are mostly class baselines rather than proportional to input
  bytes or non-RSA key-generation work. PBKDF2 follows OTP's direct/dirty
  threshold and RSA key generation is bounded dirty work. Variable-size
  modular exponentiation, message hashing, optional-backend domain parameters,
  and three-component RSA private-key reconstruction remain in the wider
  crypto performance and accounting sweep.

These are compatibility and ownership gaps, not permanent scope exclusions.
The [backlog](../process/backlog.md) is authoritative for their repair.

## Verification

Run the default crate suite and strict rustdoc:

```console
cargo test -p dreamvm-bif-crypto
cargo --config 'build.rustdocflags=["-D","warnings"]' \
  doc --no-deps -p dreamvm-bif-crypto
```

Run the optional backend separately on a host with OpenSSL 3:

```console
cargo test -p dreamvm-bif-crypto --features c-openssl
```

Current focused evidence includes:

- selected hash, PBKDF2, cipher and key owner tests with pinned byte vectors;
- `selected_streaming_resume_fault` for retained exception-terminal retry;
- selected `pkey_selected_kat`, `mlkem_kat_vectors` and `mldsa_kat_vectors`;
- the selected certificate materializer tests;
- the host-runtime `selected_crypto_hash_nif_error_terminal` test, facade
  `crypto_aead_selected_diff` and `pubkey_crypto_diff`, and CLI metadata,
  random and wrapper differentials;
- the retained [streaming fixture](../../crates/dreamvm-test-fixtures/sources/crypto_streaming_oracle.erl),
  whose public-wrapper values, copied updates and structured errors compare
  by exact Erlang term equality against pinned OTP.

Inverse direct-table integration tests and the old key-integer conversion
comparison benchmark are retired with their callback authority. Committed
oracle/vector assets remain historical and regeneration evidence; deleting
those tests does not establish missing EEP-54 or optional-provider parity.

Any BEAM-visible change needs a value or error differential against the pinned
OTP release, not only an internal round trip. Finish cross-crate changes with
`just gate`; use `just preflight` at integration checkpoints.

Selected key generation distinguishes unknown EVP key names from admitted
provider capabilities. Unknown names retain OTP's structured `evp.c` error.
Malformed ECDH curve definitions retain the distinct generation and agreement
errors from `ec.c`; valid named curves keep their existing capability result.
These projections borrow the original arguments before key effects and use the
same selected exception builder and original roots.
