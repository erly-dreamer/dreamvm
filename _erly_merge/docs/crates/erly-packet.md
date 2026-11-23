# erly-packet

Status: ready
Release: v0.1
Layer: 2 (depends only on `erly-symbols`)

## What this crate is

The sans-io implementation of OTP's `erlang:decode_packet/3` and
socket/port packet-framing grammars. Takes a borrowed byte slice, a
`PacketType`, and framing `Options`, and decodes one packet from the
head of the buffer with exact OTP boundary, truncation, continuation,
and error semantics.

Reference: `erts/emulator/beam/packet_parser.c` and
`erts/emulator/beam/erl_bif_port.c` (`decode_packet_3`,
`http_bld_string`, `http_bld_uri`, `ssl_tls_erl`) in OTP 29.

## Scope

All 15 packet grammars supported by OTP:

- `PacketType::Raw` (`0` / `raw`) -- whole non-empty buffer (`{more,
  undefined}` when empty).
- `PacketType::Sized1`, `Sized2`, `Sized4` (`1`, `2`, `4`) -- big-endian
  unsigned length header stripped from the returned payload.
- `PacketType::SunRm` (`sunrm`) -- 4-byte Sun RPC record-marking header
  with top record-end bit masked; full packet returned verbatim.
- `PacketType::Asn1` (`asn1`) -- ASN.1 BER short/long tag and short/long
  length TLV framing; full TLV returned verbatim.
- `PacketType::Cdr` (`cdr`) -- CORBA GIOP 12-byte header honouring the
  flags endianness bit; full message returned verbatim.
- `PacketType::Fcgi` (`fcgi`) -- FastCGI v1 8-byte record header; header
  kept, trailing `paddingLength` bytes stripped from the returned body.
- `PacketType::Tpkt` (`tpkt`) -- RFC 1006 v3 4-byte header with
  inclusive 16-bit total length; full TPKT returned verbatim.
- `PacketType::SslTls` (`ssl_tls`) -- 5-byte TLS record header or SSLv2
  ClientHello rewritten into a handshake record (`{ssl_tls, [],
  ContentType, {Major, Minor}, Payload}`).
- `PacketType::Line` (`line`) -- delimiter-terminated line (delimiter
  included) with `line_length` forced split and `packet_size` cap.
- `PacketType::Http` / `HttpBin` (`http` / `http_bin`) -- HTTP request
  and status start-lines (`http_request`, `http_response`, `http_error`),
  including OTP's 7 canonical method atoms, request-target URI variants
  (`'*'`, `abs_path`, `absoluteURI`, `scheme`, bare string), IPv6
  bracketed authorities, HTTP/0.9 versionless requests, and C-`int`
  wrapping digit accumulators.
- `PacketType::Httph` / `HttphBin` (`httph` / `httph_bin`) -- HTTP
  headers (`http_header`, `http_eoh`, `http_error`) with SP/HTAB folded
  continuation detection, OTP's 52 canonical header atoms and 1-based
  bit indices, and 50-byte `HTTP_MAX_NAME_LEN` title-casing for unknown
  headers.

### Public API

```text
pub use erly_symbols::Atom;

pub struct Options {
    pub packet_size: Option<usize>,
    pub line_length: Option<usize>,
    pub delimiter: u8,
}

pub fn decode_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> DecodeResult;
pub fn parse_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> PacketValue;
```

`decode_packet` returns a typed `DecodeResult` (`Ok { packet,
rest_offset }`, `More(Option<usize>)`, `Invalid`) carrying
`DecodedPacket`, `ByteSlice`, `HttpString`, `HttpMethod`, `HttpUri`, and
`HttpHeaderName` without allocating copies of sub-slices that already
live in `bytes`. `parse_packet` projects `DecodeResult` directly into
the detached `PacketValue` tree used by BIF and port callers.

## Out of scope

### Out of domain

- **Socket / port I/O and buffering.** Active/passive socket state
  machines and read loops live in runtime port/socket crates; this crate
  is pure framing over a byte slice.
- **VM heap or ETF wire allocation.** `ByteSlice::InputRange` and
  `PacketValue::InputRange` report offsets into the caller's slice so VM
  and wire adapters construct sub-binaries directly on their own target.
- **TLS cryptographic record protection or HTTP body chunked-transfer
  decoding.** OTP's `decode_packet/3` frames record headers and HTTP
  start/header lines only.

### Deferred (with engineering reason)

No current deferrals. All 15 OTP `decode_packet/3` grammars and option
interactions are implemented.

## Definition of done for v0.1

- All 15 `PacketType` variants implemented with two-phase length and
  body semantics matching `packet_parser.c`.
- Re-exports `erly_symbols::Atom` at the crate root so callers never
  need a direct dependency to name atoms carried in `DecodedPacket` or
  `PacketValue`.
- Unit tests pinning every grammar, option interaction (`packet_size`,
  `line_length`, `delimiter`), `INT_MAX` wrap guard, HTTP URI target
  form, header folding, and 50-byte title-case boundary.
- Property tests (`tests/proptest_packet.rs`) proving panic-freedom and
  slice-range invariants over arbitrary inputs and round-trip framing for
  sized packets.
- Differential oracle test (`tests/oracle.rs`) verified against
  `erlang:decode_packet/3` on the pinned OTP release.
- `#![forbid(unsafe_code)]`, Layer 2 in `xtask`, all workspace gates
  green.

## Trust model

Format-boundary crate: untrusted network bytes are the primary input in
real callers. Total over all `&[u8]` slices and `Options`: never panics,
checks `hlen.checked_add(plen)` and OTP's `i32::MAX` frame ceiling, and
returns `InputRange` offsets rather than copying multi-megabyte buffers.

## Performance budget

- Sized, raw, ASN.1, SunRM, CDR, FCGI, TPKT, and line framing perform
  **zero heap allocations** on [`decode_packet`] (`InputRange` offsets
  only).
- Known HTTP methods and all 52 known HTTP headers use `Atom::from_static`
  with zero heap allocation and zero UTF-8 re-validation.

## Test strategy

- **Inline unit tests** (`src/lib.rs`, 20 tests): per-grammar positive,
  `{more, N | undefined}`, `{error, invalid}`, `INT_MAX` overflow, SSLv2
  hello rewrite, HTTP URI forms, C-`int` port/status wrapping, header
  continuation folding, and `HTTP_MAX_NAME_LEN` boundary tests.
- **Property tests** (`tests/proptest_packet.rs`, 2 tests): totality and
  range bounds across all 15 grammars on arbitrary byte slices, plus
  `Sized1`/`Sized2`/`Sized4` round-trip framing and `{more, Total}`
  verdicts.
- **Differential oracle** (`tests/oracle.rs`): committed ETF oracle
  generated from the workspace-pinned OTP `erlang:decode_packet/3`
  covering all 15 packet types and option combinations.

## Runtime stance

Sans-io per ADR 0002. `Send + Sync + 'static`. Depends only on
`erly-symbols` + `std`.
