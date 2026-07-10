# crypto AEAD: route mainline AES-GCM through ring::aead -- 2026-07-11

Lane CA. Task #50: the `crypto_aead` NIF surface measured **~28x** OTP's
instruction count on the perf floor (`nif-perf-floor-2026-07-10.md`), the single
GROSSLY-OFF surface. The profile put 88% of the cost inside the RustCrypto
`aes-gcm` primitives (one-block-at-a-time autodetect dispatch, separate CTR +
GHASH passes) and only ~2.4% in DREAM glue -- a crypto-LIBRARY bulk-throughput
gap, not a native-boundary gap. This lane routes the mainline AES-GCM shape
through `ring::aead` (BoringSSL asm, the same class as OTP's OpenSSL), which
already backs the parity-passing `crypto:hash` path.

## Result

`scripts/perf-nif.sh` `crypto_aead` row (aes_256_gcm encrypt+decrypt, 1 MiB
payload x 1500 iters, +S1, boot-subtracted, `perf stat -r 5`), DREAM vs the
pinned OTP 29.0.1:

| build                         | DREAM ins (net) | OTP ins (net) | ratio (ins) | note |
|-------------------------------|-----------------|---------------|-------------|------|
| before (RustCrypto, floor doc)| 62.570 B        | 2.207 B       | **28.35x**  | GROSSLY-OFF |
| ring, first cut               | 4.867 B         | 2.209 B       | 2.20x       | redundant payload re-copies |
| ring + copy-tightening (this) | 4.644 B         | 2.210 B       | **2.10x**   | consumes the flattened buffer in place |

**~13.5x fewer instructions** on the AEAD surface (62.570 B -> 4.644 B). The
AES-GCM primitive itself is now at OTP parity -- the profile below shows `ring`'s
VAES/AVX2 GCM at ~12% where RustCrypto's autodetect AES was 88%. The residual
2.10x is the native-boundary payload-copy tax (shared `flatten_iodata` in-copy +
term-model `Term::binary` out-copy), NOT the crypto, and is a cross-cutting
follow-up rather than an AEAD-specific gap (see "Residual" below).

Cycles are reported but not the determination this run: the box was loaded
during the second measurement (boot cyc baseline 637 M vs 442 M on the first),
so cyc is noisy (2.10x ins / 2.54x cyc). `instructions:u` is the stable
comparator (ADR 0023 rig discipline). `crypto_hash` stayed at 0.95x ins across
the change -- the shared `ring`-backed hash path is unaffected.

Budget is 1.5x; this lands at 2.10x -- over budget but a 13.5x improvement, with
the overage now entirely in shared copy glue that the task anticipated ("if glue
becomes the bottleneck >20%, note the residual, do not chase past the budget").

## What changed

`crates/dreamvm-bif-crypto/src/cipher.rs`, `aead_impl` + three `ring_gcm_*`
helpers. The routing is centralized in `aead_impl`, ahead of the RustCrypto
per-cipher match:

- `ring_gcm_alg(name, key_len)` -- `Some(AES_128_GCM)` / `Some(AES_256_GCM)` for
  `aes_128_gcm`/`aes_256_gcm` (and the key-length-dispatched `aes_gcm` alias) at
  the matching key length; `None` otherwise (falls through to RustCrypto).
- `ring_gcm_eligible(iv, tag_or_len, encrypt)` -- true only for a 96-bit
  (12-byte) IV and a full 16-byte tag, the shape `ring::aead` GCM is fixed at.
- `ring_gcm_run(alg, key, iv, data, aad, tag_or_len, encrypt)` -- runs the op via
  `LessSafeKey::seal_in_place_append_tag` / `open_in_place`, **consuming the
  already-flattened payload `Vec` as the in-place work buffer** (no payload
  re-copy). `ring` appends the tag on seal; the code splits it back to the
  `{CipherText, Tag}` return shape and re-assembles ciphertext||tag on open.

### Routing table

| shape                                                | backend        | why |
|------------------------------------------------------|----------------|-----|
| `aes_128_gcm` / `aes_256_gcm` / `aes_gcm`, 96-bit IV, 16-byte tag | `ring::aead` | the common case; BoringSSL VAES/AVX2 GCM, OpenSSL-class |
| `aes_192_gcm` (any)                                  | `aes-gcm` 0.10 | `ring::aead` exposes no AES-192-GCM |
| any GCM, non-96-bit IV                               | `aes-gcm` 0.10 | needs manual GHASH J0 (NIST SP 800-38D S 7.1); `ring` Nonce is fixed at 12 B |
| any GCM, truncated tag (`< 16` B)                    | `aes-gcm` 0.10 | `ring`'s GCM tag is fixed at 16 B |
| `chacha20_poly1305`, `aes_*_ccm`                     | RustCrypto     | left as-is (see follow-up candidates) |

No new ADR: `ring` is already an in-tree `dreamvm-bif-crypto` dep, no C
dependency, no `unsafe`. ADR 0026's `c-openssl` covers only the exotic-curve
*correctness* tail (brainpool / binary curves / Ed448 / DSA), not this perf
reroute. Routing note recorded in `docs/crates/dreamvm-bif-crypto.md`.

## Behavioural invisibility (BEAM-compat)

AES-GCM is deterministic, so `ring` emits byte-identical ciphertext / tag /
recovered plaintext to the RustCrypto path and to OTP, and its constant-time tag
check makes the same accept/reject decision (a tag mismatch returns the atom
`error` as a value, not an exception -- OTP's `DecryptResult :: OutPlainText |
error`). Error order is preserved: a wrong key length still `badarg`s via the
per-cipher op's `try_into` (ring is only reached at the correct key length), and
an empty/other IV falls through to the RustCrypto `badarg`.

### Boundary coverage (differential vs OTP 29.0.1)

- `tests/gcm_ring_boundary_kat.rs` (NEW): the 24-row matrix
  `{aes_128,aes_192,aes_256}_gcm x {96-bit IV, non-96-bit IV} x {16-byte tag,
  12-byte tag} x {AAD, empty AAD}`, each byte-matched against OTP 29.0.1 for
  encrypt (ciphertext+tag), decrypt round-trip (plaintext), and corrupted-tag
  decrypt (atom `error`). Plus: `/6` default-tag reaches the ring path and
  matches the tag=16 vectors; the `aes_gcm` alias routes through ring for 16/32
  B keys. A structural guard pins the 4 ring rows / 20 RustCrypto rows so the
  coverage cannot silently collapse onto one backend.
- `tests/gcm_variv_kat.rs` (EXISTING): its IV=12 vectors now exercise the ring
  path against their committed OTP bytes; IV=8/16/24 and aes_192 stay on the
  RustCrypto fallback. All still green.
- Full `dreamvm-bif-crypto` suite green (162 lib + all integration binaries);
  `dreamvm-bif-ssl` cipher-negotiation / tls-handshake oracles green (TLS record
  crypto goes through rustls+ring, not this BIF -- unaffected).

## Profile (residual attribution)

`perf record -g` on a DREAM-only `aes_256_gcm` enc+dec loop (1 MiB x 600),
`scratchpad/lane-ca-aead.perf`, top symbols:

```
~12%  ring_core_..._aes_gcm_{enc,dec}_update_vaes_avx2   (the AES-GCM primitive, VAES/AVX2)
~30%  libc memcpy family (__memmove_avx_unaligned)       (payload copies -- glue)
 ~6%  dreamvm_interp::Dispatcher::run_slot               (loop dispatch; inflated by the -eval harness)
 ~4%  dreamvm_term::tagged::view / Term::clone           (term plumbing)
```

The AES-GCM work is now `ring`'s VAES/AVX2 GCM (OpenSSL-class), ~12% -- the 88%
RustCrypto autodetect-AES cost is gone. The bottleneck is memcpy (~30%): the
payload crosses the native boundary as a copy three times per op regardless of
backend --

1. `flatten_iodata` copies the input term's bytes into a `Vec` (shared crypto
   helper; every `crypto:*` BIF pays it),
2. this lane now reuses that `Vec` in place (removed the ring-path re-copy -- the
   4.867 -> 4.644 B delta), and
3. `Term::binary` copies the output `Vec` into the term heap `Arc<[u8]>`
   (term-model cost -- B2/B3 bench pins "encode Vec = 2 allocs").

## Residual: not this lane

Getting under 1.5x means removing copies (1) and (3), both **cross-cutting**:

- **Zero-copy `flatten_iodata`** for a contiguous-`binary()` input (return a
  borrow / `Cow` instead of always copying) -- helps hash / mac / cipher /
  pbkdf2, the whole crypto surface, not just AEAD. Own lane.
- **Adopt-not-copy `Term::binary(Vec)`** -- a term-model change (the same
  boxed-term copy the B2/B3 net tracks; overlaps task #40 immediate-atoms /
  term-model work).

Per the task, the reroute closes the crypto-library gap (the 28x) and the
copy-glue residual is noted, not chased with risky term-model surgery inside a
crypto lane.

## Breakthrough-watch (other RustCrypto hot surfaces `ring` covers)

Noted, not measured this lane:

- **`chacha20_poly1305`** -- `ring::aead::CHACHA20_POLY1305` exists (same
  `LessSafeKey` shape, 12-byte nonce, 16-byte tag). The identical reroute would
  drop it onto BoringSSL if it shows up hot. Currently `chacha20poly1305` 0.10.
- **AES-CTR / AES-CBC one-time** (`crypto_one_time`) -- `ring` does NOT expose a
  general one-shot CBC/CTR block-cipher API (its `aead`/`quic` surfaces are
  purpose-built), so these have no drop-in `ring` path; they stay RustCrypto.
  Not a candidate.

## Reproduce

```
DREAM_CLI_BIN=<release dreamvm> scripts/perf-nif.sh    # crypto_aead row
cargo test -p dreamvm-bif-crypto --test gcm_ring_boundary_kat --test gcm_variv_kat
```
