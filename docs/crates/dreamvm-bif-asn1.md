# dreamvm-bif-asn1

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## What this crate is

`dreamvm-bif-asn1` implements the three NIF entry points normally supplied by
OTP's `asn1rt_nif.so`, backing X.509 certificate decoding, key parsing, and TLS
handshakes in loaded OTP `public_key.beam` and `ssl.beam`:

| BIF | OTP C NIF reference (`lib/asn1/c_src/asn1_erl_nif.c`) |
| --- | --- |
| `asn1rt_nif:encode_per_complete/1` | `per_complete` |
| `asn1rt_nif:decode_ber_tlv/1` | `ber_decode_begin` |
| `asn1rt_nif:encode_ber_tlv/1` | `ber_encode` |

All three functions register on `dreamvm-core-bif` via `CoreBifRegistration` in
`src/core_bifs.rs` over the caller's `RegionOwner` heap, borrowing `RefcBin`,
`SubBin`, and `<= 64 B` `HeapBin` inputs without intermediate `.to_vec()` copies,
with `core_bif_link_anchor()` retaining the registrations in assembled VMs.

## Codec design

No external ASN.1 crate is used. OTP's `asn1rt_nif` term contract encodes class
and tag bits into a custom integer layout and represents constructed vs.
primitive TLV nodes directly as Erlang lists vs. binaries:

```text
tag_uint = ((byte & 0xC0) << 10) | (byte & 0x1F)
```

- `src/ber_document.rs` decodes BER/DER input iteratively into a term-free
  `BerDocument` arena (recording tag numbers, primitive byte ranges, ordered
  constructed children, and trailing remainder bytes) while enforcing OTP
  29.0.5's exact 511-wrapper nesting cap (`BerDecodeFailure` at wrapper 512
  raises `exit({error, {asn1, {Reason, Pos}}})`).
- `src/ber.rs` provides pure tag and length encoders (`encode_tag`,
  `encode_length`, `encoded_tlv_len`) used by `core_bifs.rs` to validate and
  emit BER TLV trees into a single pre-sized output buffer, returning
  `{error, -1}` as a value on malformed encode input.
- `src/per.rs` implements `per_complete` for every OTP PER bit-stream opcode
  (`0`, `1`, `2`, `10`, `20`, `21`, `30`, `31`, `40`..`43`, `45`..`47`),
  returning `{error, Code}` on malformed instruction lists and raising `badarg`
  only when the outer input is not an iolist.

## Boundaries and scope

- **Schema-driven PER (`decode_per`, `encode_per`)**: runs as generated Erlang
  bytecode calling `encode_per_complete/1`; there is no additional C NIF entry
  in OTP `asn1rt_nif`.
- **ASN.1 INTEGER decoding**: `decode_ber_tlv/1` returns raw octets as binaries,
  matching OTP; generated Erlang modules convert octets to integers.
- **Out of domain**: cryptographic primitives belong to
  [`dreamvm-bif-crypto`](dreamvm-bif-crypto.md); PEM armoring runs in pure-Erlang
  OTP `pubkey_pem.beam`.
- **Runtime stance**: sans-I/O and `#![forbid(unsafe_code)]` (workspace lints).

## Dependencies

- `dreamvm-core-word` (layer 4) and `dreamvm-core-heap` (layer 5): term words
  and region allocation.
- `dreamvm-core-bif` (layer 5): `CoreBifRegistration`, `CoreBifEnv`, and
  `term_ops` builders.
- `inventory`: static BIF slice registration.

## Verification

- Unit tests in `ber_document.rs`, `ber.rs`, and `per.rs` cover long-form tags
  and lengths, indefinite-length encodings, deep wrapper limits, and PER bit
  alignment opcodes.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) verify `asn1rt_nif` round-trips and error
  contracts against C BEAM.
- `tests/oracles/asn1_ber_oracle.toml` stores pinned OTP 29.0.5 vectors
  regenerable via `cargo xtask gen-asn1-oracle` (ADR 0008).

Run focused checks with:

```bash
mise exec -- cargo nextest run -p dreamvm-bif-asn1
```
