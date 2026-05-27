# dreamvm-bif-asn1

Status: in progress
Milestone: v0.4 (B3)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface consumed by OTP's `:public_key` application
and the ASN.1 compiler-generated modules. DER (Distinguished Encoding
Rules) is used throughout TLS certificate handling, key storage, and
the `:ssl` API surface that `dreamvm-bif-ssl` (C2) builds on.

The primary surface is the `asn1rt_nif` NIF BIFs that OTP's
`asn1rt_nif.so` normally provides. Backed by a pure-Rust DER/BER
implementation; no OpenSSL dependency.

Depends on `Repr::BigInt` (v0.4 P2): certificate serial numbers and
RSA key components are arbitrary-precision integers.

## Scope (v0.4 deliverable)

Per plan.md B3: DER encode/decode for `:public_key`. Depends on P2.

### v0.4 deliverable

BIF list:
- `asn1rt_nif:encode_per/2` -- PER (Packed Encoding Rules) encode.
- `asn1rt_nif:decode_per/3` -- PER decode.
- `asn1rt_nif:encode_ber_tlv/2` -- BER tag-length-value encode.
- `asn1rt_nif:decode_ber_tlv/2` -- BER tag-length-value decode.

These four BIFs cover the surface exercised by OTP's `:public_key`
module for X.509 certificate parsing and `:ssl` certificate validation.

### Deferred from v0.4 scope

- **Full ASN.1 schema compilation.** The OTP ASN.1 compiler generates
  Erlang modules from ASN.1 schemas; those generated modules call
  into `asn1rt_nif`. Compiling arbitrary schemas is out of scope;
  only the NIF BIF bodies need to work for the schemas `:public_key`
  ships with OTP.

## Out of scope

### Out of domain

- Public key cryptography operations (RSA sign/verify, EC operations).
  Those live in `dreamvm-bif-crypto` (A2) or `dreamvm-bif-ssl` (C2).

## Test strategy

- Unit tests: encode a known DER certificate fragment; decode it back;
  round-trip must be identity.
- Differential oracle: compare DREAM's BER/DER output to OTP's
  `asn1rt_nif` output for a curated set of inputs. Per ADR 0008.
- No mocked inputs; use real DER bytes from OTP's test vectors.

## Runtime stance

Sans-io. Pure data conversion. Per ADR 0002.

## Dependencies (planned for B3)

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- A pure-Rust DER/BER library (TBD at B3 buildout; candidate: `rasn`
  or `der` from the RustCrypto project).

## Definition of done (v0.4 B3)

- Four `asn1rt_nif` BIFs implemented via `#[bif]`.
- Unit tests covering encode/decode round-trips and error paths.
- Differential oracle for curated BER/DER inputs.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **DER library choice.** `rasn`, `der` (RustCrypto), or a custom
  implementation? Decide at B3 buildout by checking which library
  correctly handles OTP's generated BER/DER output for `:public_key`.
