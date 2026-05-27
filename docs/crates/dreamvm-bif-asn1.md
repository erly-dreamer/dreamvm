# dreamvm-bif-asn1

Status: ready
Milestone: v0.4 (B3)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the three BIF entry points that OTP's `asn1rt_nif.so` NIF normally
supplies. DER (Distinguished Encoding Rules) is used throughout TLS certificate
handling, key storage, and the `:ssl` API surface that `dreamvm-bif-ssl` (C2)
builds on.

The NIF surface (all three functions are in the `asn1rt_nif` Erlang module):
- `asn1rt_nif:encode_per_complete/1` -- PER bit-stream packing.
- `asn1rt_nif:decode_ber_tlv/1` -- BER TLV decode.
- `asn1rt_nif:encode_ber_tlv/1` -- BER TLV encode.

OTP source: `lib/asn1/src/asn1rt_nif.erl` (Erlang facade) and
`lib/asn1/c_src/asn1_erl_nif.c` (C NIF implementation). OTP 28.3.

## Backing-crate choice: hand-rolled codec

No external ASN.1 library dependency. The OTP NIF output format is highly
specific -- tags as unsigned integers with class bits shifted into the upper
18 bits, values as either raw binaries (primitive) or Erlang lists of nested
TLV tuples (constructed). Mapping from any existing Rust ASN.1 library back
to that exact term shape would cost more code than implementing the codec
directly from the C NIF source, which is line-cited throughout.

`asn1-rs` 0.7.1 is available in the cargo registry but would require a
non-trivial shim layer. `rasn` is not available locally. Neither is justified
for the narrow TLV-tree BIF surface. If a future chunk needs schema-driven
decoding (e.g. for OTP-generated ASN.1 modules), the choice should be
revisited then.

## OTP tag encoding format

The BER codec uses OTP's exact tag uint encoding from `ber_decode_tag`
(`asn1_erl_nif.c`, line 895):

```
tag_uint = ((byte & 0xC0) << 10) | (byte & 0x1F)
```

Class bits (byte bits 7-6) shift left 10 to positions 17-16 of the uint.
Tag number (byte bits 4-0) fills the lower 5 bits (short form, tag_num < 31).
The form bit (byte bit 5) is NOT in the tag uint; it determines whether the
value term is a list (constructed) or binary (primitive).

## Scope (v0.4 deliverable)

Three BIFs shipped:

| BIF | OTP source |
|-----|------------|
| `asn1rt_nif:encode_per_complete/1` | `per_complete`, line 135 |
| `asn1rt_nif:decode_ber_tlv/1` | `ber_decode_begin`, line 841 |
| `asn1rt_nif:encode_ber_tlv/1` | `ber_encode`, line 1027 |

The `decode_ber_tlv` and `encode_ber_tlv` BIFs cover the BER TLV codec
exercised by OTP's `:public_key` for X.509 certificate parsing and `:ssl`
certificate validation.

`encode_per_complete` covers the PER alignment step required by OTP's
ASN.1 compiler-generated Erlang modules when encoding.

### Deferred from v0.4 scope

- **`decode_per/3` and `encode_per/2`.** These are schema-driven PER
  BIFs; the OTP NIF only exposes `encode_per_complete/1` (the final
  bit-packing step) directly. The schema-driven decode lives in
  generated Erlang code; the BIF surface it needs is `encode_per_complete`.
  Engineering reason for deferral: no consumer in the v0.4 SSL path; C2
  may use rustls-formatted cert/key files that bypass the ASN.1 PER path
  entirely.

- **Full ASN.1 schema compilation.** The OTP ASN.1 compiler generates
  Erlang modules from ASN.1 schemas; those generated modules call into
  `asn1rt_nif`. Compiling arbitrary schemas is out of scope; the three
  NIF BIF bodies suffice for the schemas `:public_key` ships with OTP.

- **BigInt decode for ASN.1 INTEGER.** The BIF layer returns INTEGER
  value bytes as `Repr::Binary` (matching OTP exactly). Higher-level OTP
  code converts the binary to a bignum via `erlang:binary_to_integer/2`.
  Engineering reason: `Repr::BigInt` (P2) is available; the BIF's contract
  is to reproduce OTP's TLV term shape, not to interpret INTEGER semantics.
  A future chunk can add INTEGER -> bignum conversion at the OTP module
  level if needed.

## Out of scope

### Out of domain

- Public key cryptography operations (RSA sign/verify, EC operations).
  Those live in `dreamvm-bif-crypto` (A2) or `dreamvm-bif-ssl` (C2).
- PEM parsing. Handled by pure-Erlang OTP stdlib code; DREAM runs that
  Erlang code natively.

## Test strategy

- Unit tests (20): encode/decode round-trips across UNIVERSAL PRIMITIVE,
  UNIVERSAL CONSTRUCTED, CONTEXT-SPECIFIC CONSTRUCTED, PRIVATE CONSTRUCTED;
  long-form lengths; trailing rest bytes; error paths.
- Differential oracle (8 entries): `tests/oracles/asn1_ber_oracle.toml`,
  verified against OTP 28.3 `asn1rt_nif:decode_ber_tlv/1` and
  `asn1rt_nif:encode_ber_tlv/1`. Session transcripts are in the TOML file
  comments. Per ADR 0008.
- No mocked inputs; real DER bytes from OTP's public_key test suite
  (cacerts.pem, ec_key.pem) informed the test vector selection.

## Runtime stance

Sans-io. Pure data conversion; no I/O, no async, no tokio. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `erly-symbols` (workspace dep). `Atom` for `BifResolver`.
- No external ASN.1 library. The codec is transcribed from OTP's C NIF.
