# dreamvm-bif-asn1

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the three BIF entry points that OTP's `asn1rt_nif.so` NIF normally
supplies. DER (Distinguished Encoding Rules) is used throughout TLS certificate
handling, key storage, and the `:ssl` API surface that `dreamvm-bif-ssl`
builds on.

The NIF surface (all three functions are in the `asn1rt_nif` Erlang module):

- `asn1rt_nif:encode_per_complete/1`: PER bit-stream packing.
- `asn1rt_nif:decode_ber_tlv/1`: BER TLV decode.
- `asn1rt_nif:encode_ber_tlv/1`: BER TLV encode.

OTP source: `lib/asn1/src/asn1rt_nif.erl` (Erlang facade) and
`lib/asn1/c_src/asn1_erl_nif.c` (C NIF implementation). OTP 29.0.5.

## Backing-crate choice: hand-rolled codec

No external ASN.1 library dependency. The OTP NIF output format is highly
specific: tags are unsigned integers with class bits shifted into the upper
18 bits, and values are either raw binaries (primitive) or Erlang lists of
nested TLV tuples (constructed). Mapping from any existing Rust ASN.1 library
back to that exact term shape would cost more code than implementing the codec
directly from the C NIF source, which is line-cited throughout.

`asn1-rs` 0.7.1 is available in the cargo registry but would require a
non-trivial shim layer. `rasn` is not available locally. Neither is justified
for the narrow TLV-tree BIF surface. If a future chunk needs schema-driven
decoding (e.g. for OTP-generated ASN.1 modules), the choice should be
revisited then.

The decoder first produces a hidden, Term-free owned `BerDocument`. Its flat
node table retains source ranges, ordered children, physical tag and length
forms, indefinite end-of-contents boundaries, and the trailing input range.
The BIF is the immediate renderer of that document into OTP's nested term
shape. Same-layer workspace consumers may use this hidden byte-tree boundary
to share BER acceptance, but it exposes neither raw `Term` construction nor
certificate-schema interpretation.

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

- **`decode_per/3` and `encode_per/2` are not a BIF target (moot).** They
  are not `asn1rt_nif` exports: schema-driven PER encode/decode runs as
  ordinary generated Erlang (the ASN.1 compiler's `*_per`/`asn1rt_per_*`
  output) that calls down to `encode_per_complete/1` for the final
  bit-packing step. This is the one PER NIF surface DREAM implements. There
  is no NIF to add here; the schema-driven PER runtime already works as native
  BEAM code over `encode_per_complete/1`. An earlier note framed this as a
  "no consumer in the v0.4 SSL path" deferral. That reason was misleading
  because the target is moot, not deferred.

- **Full ASN.1 schema compilation.** The OTP ASN.1 compiler generates
  Erlang modules from ASN.1 schemas; those generated modules call into
  `asn1rt_nif`. Compiling arbitrary schemas is out of scope; the three
  NIF BIF bodies suffice for the schemas `:public_key` ships with OTP.

- **BigInt decode for ASN.1 INTEGER.** The BIF layer returns INTEGER
  value bytes as `Repr::Binary` (matching OTP exactly). Higher-level OTP
  code converts the binary to a bignum via `erlang:binary_to_integer/2`.
  Engineering reason: `Repr::BigInt` is available; the BIF's contract
  is to reproduce OTP's TLV term shape, not to interpret INTEGER semantics.
  A future chunk can add INTEGER -> bignum conversion at the OTP module
  level if needed.

## Out of scope

### Out of domain

- Public key cryptography operations (RSA sign/verify, EC operations).
  Those live in `dreamvm-bif-crypto` or `dreamvm-bif-ssl`.
- PEM parsing. Handled by pure-Erlang OTP stdlib code; DREAM runs that
  Erlang code natively.

## Test strategy

- Unit tests: BER encode/decode round-trips across UNIVERSAL PRIMITIVE and
  CONSTRUCTED tags; iolist inputs; decode error positions; the
  `encode_ber_tlv` `{error, -1}` return; property comparison against the
  former recursive encoder; 20,000-level encode nesting on a 128 KiB Rust
  stack; PER opcode smoke checks.
- Differential oracle (`tests/oracles/asn1_ber_oracle.toml`): generated by
  `cargo xtask gen-asn1-oracle`, which drives OTP 29.0.5's
  `asn1rt_nif:{encode_per_complete,decode_ber_tlv,encode_ber_tlv}/1` over a
  fixed fixture table. Covers every PER instruction opcode (0, 1, 2, 10, 20,
  21, 30, 31, 40, 41, 42, 43, 45, 46, 47 + combinations + the malformed-opcode
  error path) plus BER decode/roundtrip vectors, BER decode-error shapes
  (`{error, {asn1, {Reason, Pos}}}` reason atom + byte position), and direct
  `encode_ber_tlv/1` inputs (including the out-of-`u32`-tag and bad-value
  `{error, -1}` paths). No hand-edits; the provenance header carries the
  regeneration command. Per ADR 0008.
- No mocked inputs; real DER bytes from OTP's public_key test suite informed
  the BER vector selection.

## Definition of done

- All three `asn1rt_nif` BIFs (`encode_per_complete/1`, `decode_ber_tlv/1`,
  `encode_ber_tlv/1`) registered via `#[bif]` and resolvable through the
  crate's `BifTable`.
- BER decode/encode produce byte-identical results to OTP's `asn1rt_nif` on
  the differential fixture table, including the constructed/primitive form
  distinction and long-form tag/length handling.
- BER decode failures raise `exit({error, {asn1, {Reason, Pos}}})` with the
  OTP reason atom and byte position; `encode_ber_tlv/1` returns `{error, -1}`
  (a value, not an exception) on malformed input, matching the NIF contract.
- PER `encode_per_complete/1` packs every implemented instruction opcode
  byte-identically to OTP and returns `{error, Code}` on a malformed stream.
- Differential oracle committed and green, regenerable via
  `cargo xtask gen-asn1-oracle` against the `mise.toml`-pinned OTP (ADR 0008).

## Performance budget

- Workload: BER TLV decode/encode of X.509 certificates during TLS handshake
  (the `:public_key` / `:ssl` certificate path), plus PER bit-stream packing
  for ASN.1-compiler-generated modules.
- Budget: no dedicated latency target. BER encoding first validates and sizes
  into a flat, heap-backed preorder plan, then emits into one pre-sized output
  buffer. Planning and emission are iterative. A constructed node owns no
  scratch payload buffer, so encoded descendants are copied only into the
  final output rather than once per ancestor. Proper-list spines are validated
  before their children to retain the former malformed-input failure order.
- Benchmark: `cargo bench -p dreamvm-bif-asn1 --bench ber_encode`. It compares
  production dispatch with a benchmark-only reproduction of the former recursive
  encoder on a 256-level tree with a 4 KiB leaf (the repeated-subtree-copy
  stress case) and a 256-child shallow tree with 32-byte leaves (the
  wide-tree counterweight). A committed DER leaf certificate supplies the
  representative X.509 row. The former row reproduces the shim's owned
  argument and returned binary around the removed body; the production row
  uses ordinary BIF dispatch, so it also includes the registry dispatch
  overhead.

## Runtime stance

Sans-io. Pure data conversion; no I/O, no async, no tokio. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `erly-symbols` (workspace dep). `Atom` for `BifResolver`.
- No external ASN.1 library. The codec is transcribed from OTP's C NIF.
