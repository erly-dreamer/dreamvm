//! Sans-I/O packet framing and protocol decoders matching OTP's
//! `erlang:decode_packet/3` and port packet drivers.
//!
//! Covers all 15 OTP packet grammars (`raw` / `0`, `1`, `2`, `4`, `asn1`,
//! `sunrm`, `cdr`, `fcgi`, `tpkt`, `ssl_tls`, `line`, `http`, `http_bin`,
//! `httph`, and `httph_bin`) over borrowed byte slices with zero I/O, zero
//! runtime dependencies, and zero VM-internal word types.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::packet::{
//!     DecodeResult, DecodedPacket, HttpMethod, HttpUri, Options, PacketType, decode_packet,
//! };
//!
//! let buf = b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n";
//! let res = decode_packet(PacketType::HttpBin, buf, &Options::default());
//! assert_eq!(
//!     res,
//!     DecodeResult::Ok {
//!         packet: DecodedPacket::HttpRequest {
//!             method: HttpMethod::Known(erly_etf::packet::Atom::from_static("GET")),
//!             uri: HttpUri::AbsPath(erly_etf::packet::HttpString::InputRange { start: 4, len: 8 }),
//!             version: (1, 1),
//!         },
//!         rest_offset: 23,
//!     }
//! );
//! ```
//!
//! ## Two-level surface
//!
//! - [`decode_packet`] returns a strongly-typed [`DecodeResult`] (`Ok`,
//!   `More`, `Invalid`) carrying [`DecodedPacket`] variants with zero-copy
//!   [`ByteSlice`] / [`HttpString`] input ranges wherever OTP builds a
//!   sub-binary over the source buffer.
//! - [`parse_packet`] projects [`decode_packet`] directly into the detached
//!   [`PacketValue`] term tree (`{ok, Packet, Rest}` / `{more, Len | undefined}`
//!   / `{error, invalid}`) used by BIF and port adapters to materialize heap
//!   or ETF terms in one pass.
//!
//! ## References
//!
//! Implemented against OTP 29 `erts/emulator/beam/packet_parser.c` and
//! `erts/emulator/beam/erl_bif_port.c` (`decode_packet_3`, `http_bld_*`,
//! `ssl_tls_erl`).

pub use erly_symbols::Atom;

/// Decoded `erlang:decode_packet/3` options.
///
/// Reference: `erts/emulator/beam/erl_bif_port.c` (`decode_packet_3`).
/// `packet_size` caps the mode-specific extent each mode declares
/// (`max_plen`): the declared body length for the sized / `sunrm` / `cdr` /
/// `tpkt` / `asn1` modes, content plus padding for `fcgi`, the TLS record
/// body for `ssl_tls`, and the whole line for `line` and HTTP modes
/// ([`PacketType::Raw`] reads no options; a standalone `\n` / `\r\n` HTTP
/// blank line completes without a cap check).
/// `line_length` truncates over-long lines (`trunc_len`) and acts as
/// fallback `max_plen` for HTTP modes when `packet_size` is unset, and
/// `delimiter` overrides `\n` for [`PacketType::Line`] (OTP's
/// `{line_delimiter, _}` option). `None` mirrors
/// OTP's `0` (no limit); a present bound applies literally to that
/// mode-specific extent, so `Some(0)` rejects any non-empty extent, a
/// setting OTP cannot express (its adapters normalize zero to `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// `max_plen`: packet body length cap (`None` = unlimited / OTP `0`;
    /// a literal `Some(0)` applies a zero bound).
    pub packet_size: Option<usize>,
    /// `trunc_len`: line truncation length (`None` = unlimited / OTP `0`).
    pub line_length: Option<usize>,
    /// Line terminator byte for [`PacketType::Line`] (OTP's
    /// `{line_delimiter, _}`). Defaults to `b'\n'`.
    pub delimiter: u8,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            packet_size: None,
            line_length: None,
            delimiter: b'\n',
        }
    }
}

/// Closed set of all 15 packet grammars supported by `erlang:decode_packet/3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketType {
    /// `0` or `raw`: consume any non-empty buffer as one binary packet.
    Raw,
    /// `1`: 1-byte big-endian unsigned payload length prefix (stripped).
    Sized1,
    /// `2`: 2-byte big-endian unsigned payload length prefix (stripped).
    Sized2,
    /// `4`: 4-byte big-endian unsigned payload length prefix (stripped).
    Sized4,
    /// `sunrm`: Sun RPC 4-byte big-endian record marker (top bit masked; header retained).
    SunRm,
    /// `asn1`: ASN.1 BER framing (short/long tag & length). The wire bytes
    /// are retained verbatim; the parser measures the extent only and does
    /// not validate BER content, so an indefinite-length (`0x80`) header
    /// frames a header-only packet.
    Asn1,
    /// `cdr`: CORBA GIOP 12-byte header with endianness flag (full message retained).
    Cdr,
    /// `fcgi`: FastCGI v1 8-byte record header (header retained; trailing padding stripped).
    Fcgi,
    /// `tpkt`: RFC 1006 TPKT v3 4-byte header with inclusive 16-bit length (header retained).
    Tpkt,
    /// `ssl_tls`: 5-byte TLS record or SSLv2 ClientHello rewritten to handshake record.
    SslTls,
    /// `line`: delimiter-terminated line (delimiter retained unless truncated at `line_length`).
    Line,
    /// `http`: HTTP request/status start-line with charlist strings.
    Http,
    /// `http_bin`: HTTP request/status start-line with binary strings.
    HttpBin,
    /// `httph`: HTTP header / end-of-headers line (with continuation folding) and charlist strings.
    Httph,
    /// `httph_bin`: HTTP header / end-of-headers line (with continuation folding) and binary strings.
    HttphBin,
}

impl PacketType {
    /// Parse the atom name accepted by `erlang:decode_packet/3`.
    #[must_use]
    pub fn from_atom(s: &str) -> Option<Self> {
        match s {
            "raw" => Some(Self::Raw),
            "line" => Some(Self::Line),
            "asn1" => Some(Self::Asn1),
            "sunrm" => Some(Self::SunRm),
            "cdr" => Some(Self::Cdr),
            "fcgi" => Some(Self::Fcgi),
            "tpkt" => Some(Self::Tpkt),
            "ssl_tls" => Some(Self::SslTls),
            "http" => Some(Self::Http),
            "http_bin" => Some(Self::HttpBin),
            "httph" => Some(Self::Httph),
            "httph_bin" => Some(Self::HttphBin),
            _ => None,
        }
    }

    /// Parse the integer header-width selector accepted by `erlang:decode_packet/3`.
    #[must_use]
    pub fn from_int(i: i64) -> Option<Self> {
        match i {
            0 => Some(Self::Raw),
            1 => Some(Self::Sized1),
            2 => Some(Self::Sized2),
            4 => Some(Self::Sized4),
            _ => None,
        }
    }
}

/// Binary payload produced by a packet decoder: either a zero-copy range into
/// the input buffer or synthesized bytes (e.g. rewritten SSLv2 ClientHello).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByteSlice {
    /// Sub-slice `source[start..start + len]` of the input buffer.
    InputRange {
        /// Byte offset into the input slice.
        start: usize,
        /// Byte length of the sub-slice.
        len: usize,
    },
    /// Owned bytes synthesized during protocol rewriting.
    Owned(Vec<u8>),
}

impl ByteSlice {
    /// Resolve this payload against the `source` slice passed to [`decode_packet`].
    #[must_use]
    pub fn as_bytes<'a>(&'a self, source: &'a [u8]) -> &'a [u8] {
        match self {
            Self::InputRange { start, len } => &source[*start..*start + *len],
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }

    fn from_subslice(source: &[u8], slice: &[u8]) -> Self {
        let source_start = source.as_ptr() as usize;
        let slice_start = slice.as_ptr() as usize;
        if let Some(start) = slice_start.checked_sub(source_start)
            && let Some(end) = start.checked_add(slice.len())
            && source.get(start..end) == Some(slice)
        {
            return Self::InputRange {
                start,
                len: slice.len(),
            };
        }
        Self::Owned(slice.to_vec())
    }

    fn into_packet_value(self) -> PacketValue {
        match self {
            Self::InputRange { start, len } => PacketValue::InputRange { start, len },
            Self::Owned(bytes) => PacketValue::Binary(bytes),
        }
    }
}

/// HTTP string representation controlled by `http`/`httph` (charlist) vs
/// `http_bin`/`httph_bin` (binary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpString {
    /// Binary sub-slice of the input (`http_bin` / `httph_bin`).
    InputRange {
        /// Byte offset into the input slice.
        start: usize,
        /// Byte length of the sub-slice.
        len: usize,
    },
    /// Synthesized binary (`http_bin` / `httph_bin`, e.g. title-cased unknown header name or `"/"`).
    Binary(Vec<u8>),
    /// Erlang charlist of raw byte values (`http` / `httph`).
    Charlist(Vec<u8>),
}

impl HttpString {
    fn from_subslice(source: &[u8], bytes: &[u8], binary_form: bool) -> Self {
        if binary_form {
            match ByteSlice::from_subslice(source, bytes) {
                ByteSlice::InputRange { start, len } => Self::InputRange { start, len },
                ByteSlice::Owned(vec) => Self::Binary(vec),
            }
        } else {
            Self::Charlist(bytes.to_vec())
        }
    }

    fn into_packet_value(self) -> PacketValue {
        match self {
            Self::InputRange { start, len } => PacketValue::InputRange { start, len },
            Self::Binary(bytes) => PacketValue::Binary(bytes),
            Self::Charlist(bytes) => PacketValue::ByteList(bytes),
        }
    }
}

/// HTTP request method in `{http_request, Method, Uri, Version}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpMethod {
    /// One of OTP's 7 canonical methods (`OPTIONS`, `GET`, `HEAD`, `POST`, `PUT`, `DELETE`, `TRACE`).
    Known(Atom),
    /// Any other method token, encoded per `http` vs `http_bin`.
    Custom(HttpString),
}

impl HttpMethod {
    fn into_packet_value(self) -> PacketValue {
        match self {
            Self::Known(atom) => PacketValue::Atom(atom),
            Self::Custom(s) => s.into_packet_value(),
        }
    }
}

/// HTTP request target in `{http_request, Method, Uri, Version}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpUri {
    /// Atom `'*'`.
    Star,
    /// `{abs_path, Path}`.
    AbsPath(HttpString),
    /// `{absoluteURI, http | https, Host, Port | undefined, Path}`.
    AbsoluteUri {
        /// `http` or `https`.
        scheme: Atom,
        /// Authority host slice.
        host: HttpString,
        /// Parsed C-`int` port when non-zero digits-only, or `None` (`undefined`).
        port: Option<i32>,
        /// Request path (defaults to `"/"` when omitted in authority-only URL).
        path: HttpString,
    },
    /// `{scheme, Scheme, Rest}`.
    Scheme {
        /// Scheme prefix before `:`.
        scheme: HttpString,
        /// Remainder after `:`.
        rest: HttpString,
    },
    /// Bare `URI_STRING` without `/` or `:`.
    String(HttpString),
}

impl HttpUri {
    fn into_packet_value(self) -> PacketValue {
        match self {
            Self::Star => PacketValue::Atom(Atom::from_static("*")),
            Self::AbsPath(path) => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("abs_path")),
                path.into_packet_value(),
            ]),
            Self::AbsoluteUri {
                scheme,
                host,
                port,
                path,
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("absoluteURI")),
                PacketValue::Atom(scheme),
                host.into_packet_value(),
                match port {
                    Some(p) => PacketValue::Integer(i64::from(p)),
                    None => PacketValue::Atom(Atom::from_static("undefined")),
                },
                path.into_packet_value(),
            ]),
            Self::Scheme { scheme, rest } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("scheme")),
                scheme.into_packet_value(),
                rest.into_packet_value(),
            ]),
            Self::String(s) => s.into_packet_value(),
        }
    }
}

/// Normalized header field name in `{http_header, Bit, Name, Oname, Value}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpHeaderName {
    /// One of OTP's 52 canonical header atoms (with non-zero 1-based `bit`).
    Known(Atom),
    /// Unknown header name (title-cased when `<= 50` bytes, verbatim when `> 50` bytes).
    Custom(HttpString),
}

impl HttpHeaderName {
    fn into_packet_value(self) -> PacketValue {
        match self {
            Self::Known(atom) => PacketValue::Atom(atom),
            Self::Custom(s) => s.into_packet_value(),
        }
    }
}

/// Structured protocol payload decoded from a complete packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedPacket {
    /// Plain binary packet (`raw`, `1`, `2`, `4`, `sunrm`, `asn1`, `cdr`, `fcgi`, `tpkt`, `line`).
    Binary(ByteSlice),
    /// `{ssl_tls, [], ContentType, {Major, Minor}, Payload}`.
    SslTls {
        /// TLS content type (22 for rewritten SSLv2 ClientHello).
        content_type: u8,
        /// `{Major, Minor}` protocol version.
        version: (u8, u8),
        /// Record body (or synthesized 4-byte handshake header + body for SSLv2).
        payload: ByteSlice,
    },
    /// `{http_request, Method, Uri, {Major, Minor}}`.
    HttpRequest {
        /// Request method.
        method: HttpMethod,
        /// Request target URI.
        uri: HttpUri,
        /// `{Major, Minor}` HTTP version (`{0, 9}` when omitted).
        version: (i32, i32),
    },
    /// `{http_response, {Major, Minor}, Status, Phrase}`.
    HttpResponse {
        /// `{Major, Minor}` HTTP version.
        version: (i32, i32),
        /// Status code (accumulated as 32-bit signed integer per OTP).
        status: i32,
        /// Reason phrase.
        phrase: HttpString,
    },
    /// `{http_header, Bit, Name, Oname, Value}`.
    HttpHeader {
        /// 1-based index into OTP's 52 known headers, or `0` for unknown headers.
        bit: u8,
        /// Canonical atom or title-cased unknown name.
        name: HttpHeaderName,
        /// Raw wire header name before normalization.
        original_name: HttpString,
        /// Header value (with leading post-colon SP/HTAB stripped; folded lines retained).
        value: HttpString,
    },
    /// `http_eoh` (blank line terminating HTTP headers).
    HttpEoh,
    /// `{http_error, Line}` (malformed HTTP start-line or header line, EOL preserved).
    HttpError(HttpString),
}

impl DecodedPacket {
    /// Convert this structured packet into its detached [`PacketValue`] shape.
    #[must_use]
    pub fn into_packet_value(self) -> PacketValue {
        match self {
            Self::Binary(slice) => slice.into_packet_value(),
            Self::SslTls {
                content_type,
                version: (major, minor),
                payload,
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ssl_tls")),
                PacketValue::Nil,
                PacketValue::Integer(i64::from(content_type)),
                PacketValue::Tuple(vec![
                    PacketValue::Integer(i64::from(major)),
                    PacketValue::Integer(i64::from(minor)),
                ]),
                payload.into_packet_value(),
            ]),
            Self::HttpRequest {
                method,
                uri,
                version: (major, minor),
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("http_request")),
                method.into_packet_value(),
                uri.into_packet_value(),
                PacketValue::Tuple(vec![
                    PacketValue::Integer(i64::from(major)),
                    PacketValue::Integer(i64::from(minor)),
                ]),
            ]),
            Self::HttpResponse {
                version: (major, minor),
                status,
                phrase,
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("http_response")),
                PacketValue::Tuple(vec![
                    PacketValue::Integer(i64::from(major)),
                    PacketValue::Integer(i64::from(minor)),
                ]),
                PacketValue::Integer(i64::from(status)),
                phrase.into_packet_value(),
            ]),
            Self::HttpHeader {
                bit,
                name,
                original_name,
                value,
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("http_header")),
                PacketValue::Integer(i64::from(bit)),
                name.into_packet_value(),
                original_name.into_packet_value(),
                value.into_packet_value(),
            ]),
            Self::HttpEoh => PacketValue::Atom(Atom::from_static("http_eoh")),
            Self::HttpError(line) => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("http_error")),
                line.into_packet_value(),
            ]),
        }
    }
}

/// Outcome of [`decode_packet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeResult {
    /// Complete packet decoded; `rest_offset` is the byte offset of `Rest` in `bytes`.
    Ok {
        /// Decoded packet payload.
        packet: DecodedPacket,
        /// Offset of unconsumed trailing bytes (`&bytes[rest_offset..]`).
        rest_offset: usize,
    },
    /// Incomplete packet: `Some(total)` when total packet length is known, `None` (`undefined`) otherwise.
    More(Option<usize>),
    /// Malformed packet (`{error, invalid}`).
    Invalid,
}

impl DecodeResult {
    /// Project this outcome into the `{ok, Packet, Rest}` / `{more, _}` /
    /// `{error, invalid}` [`PacketValue`] tree for `source`.
    ///
    /// # Panics
    ///
    /// Panics when a caller-constructed `More(Some(total))` carries a
    /// total past the `i64` [`PacketValue::Integer`] field.
    /// [`decode_packet`] itself never produces one: its declared lengths
    /// are capped at `i32::MAX` before a `More` result is built.
    #[must_use]
    pub fn into_packet_value(self, source: &[u8]) -> PacketValue {
        match self {
            Self::Ok {
                packet,
                rest_offset,
            } => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                packet.into_packet_value(),
                PacketValue::InputRange {
                    start: rest_offset,
                    len: source.len() - rest_offset,
                },
            ]),
            Self::More(Some(total)) => {
                // A wrapped count would project as a negative length.
                let total =
                    i64::try_from(total).expect("packet length exceeds the i64 PacketValue field");
                PacketValue::Tuple(vec![
                    PacketValue::Atom(Atom::from_static("more")),
                    PacketValue::Integer(total),
                ])
            }
            Self::More(None) => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("more")),
                PacketValue::Atom(Atom::from_static("undefined")),
            ]),
            Self::Invalid => PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("error")),
                PacketValue::Atom(Atom::from_static("invalid")),
            ]),
        }
    }
}

/// Detached packet-result tree mirroring OTP's `decode_packet/3` return
/// term.
///
/// [`PacketValue::InputRange`] leaves are source-relative: they index the
/// buffer passed to [`decode_packet`] and need that slice to materialize
/// their bytes (see [`ByteSlice::as_bytes`] and
/// [`DecodeResult::into_packet_value`]); every other leaf owns its bytes.
/// HTTP charlists use a flat [`PacketValue::ByteList`] representation so long
/// headers do not build deeply nested cons chains prior to heap admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacketValue {
    /// An Erlang atom.
    Atom(Atom),
    /// A signed integer.
    Integer(i64),
    /// Newly allocated binary bytes.
    Binary(Vec<u8>),
    /// Zero-copy sub-binary range `source[start..start + len]` into the input slice.
    InputRange {
        /// Byte offset into the input buffer.
        start: usize,
        /// Byte length.
        len: usize,
    },
    /// Proper list of byte integers (`0..=255`).
    ByteList(Vec<u8>),
    /// Tuple of elements.
    Tuple(Vec<Self>),
    /// Empty list `[]`.
    Nil,
}

/// Decode one packet from `bytes` according to `ptype` and `opts` into a
/// structured [`DecodeResult`].
#[must_use]
pub fn decode_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> DecodeResult {
    match ptype {
        PacketType::Raw => parse_raw(bytes),
        PacketType::Sized1 => parse_sized(bytes, 1, opts),
        PacketType::Sized2 => parse_sized(bytes, 2, opts),
        PacketType::Sized4 => parse_sized(bytes, 4, opts),
        PacketType::SunRm => parse_sunrm(bytes, opts),
        PacketType::Asn1 => parse_asn1(bytes, opts),
        PacketType::Cdr => parse_cdr(bytes, opts),
        PacketType::Fcgi => parse_fcgi(bytes, opts),
        PacketType::Tpkt => parse_tpkt(bytes, opts),
        PacketType::SslTls => parse_ssl_tls(bytes, opts),
        PacketType::Line => parse_line(bytes, opts),
        PacketType::Http | PacketType::HttpBin => {
            parse_http_start_line(bytes, opts, ptype == PacketType::HttpBin)
        }
        PacketType::Httph | PacketType::HttphBin => {
            parse_http_header(bytes, opts, ptype == PacketType::HttphBin)
        }
    }
}

/// Decode one packet from `bytes` and project it directly into [`PacketValue`].
#[must_use]
pub fn parse_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> PacketValue {
    decode_packet(ptype, bytes, opts).into_packet_value(bytes)
}

enum LengthVerdict {
    Complete(usize),
    More(Option<usize>),
    Error,
}

fn finish_as_is(verdict: LengthVerdict, body_strip_tail: usize) -> DecodeResult {
    match verdict {
        LengthVerdict::Error => DecodeResult::Invalid,
        LengthVerdict::More(total) => DecodeResult::More(total),
        LengthVerdict::Complete(total) => DecodeResult::Ok {
            packet: DecodedPacket::Binary(ByteSlice::InputRange {
                start: 0,
                len: total - body_strip_tail,
            }),
            rest_offset: total,
        },
    }
}

fn remain(bytes_len: usize, hlen: usize, plen: usize, packet_size: Option<usize>) -> LengthVerdict {
    if let Some(max) = packet_size
        && plen > max
    {
        return LengthVerdict::Error;
    }
    let Some(total) = hlen.checked_add(plen) else {
        return LengthVerdict::Error;
    };
    if total > i32::MAX as usize {
        return LengthVerdict::Error;
    }
    if bytes_len < total {
        LengthVerdict::More(Some(total))
    } else {
        LengthVerdict::Complete(total)
    }
}

fn parse_raw(bytes: &[u8]) -> DecodeResult {
    if bytes.is_empty() {
        return DecodeResult::More(None);
    }
    DecodeResult::Ok {
        packet: DecodedPacket::Binary(ByteSlice::InputRange {
            start: 0,
            len: bytes.len(),
        }),
        rest_offset: bytes.len(),
    }
}

fn parse_sized(bytes: &[u8], hlen: usize, opts: &Options) -> DecodeResult {
    if bytes.len() < hlen {
        return DecodeResult::More(None);
    }
    let plen = read_be(&bytes[..hlen]);
    match remain(bytes.len(), hlen, plen, opts.packet_size) {
        LengthVerdict::Error => DecodeResult::Invalid,
        LengthVerdict::More(total) => DecodeResult::More(total),
        LengthVerdict::Complete(total) => DecodeResult::Ok {
            packet: DecodedPacket::Binary(ByteSlice::InputRange {
                start: hlen,
                len: total - hlen,
            }),
            rest_offset: total,
        },
    }
}

fn parse_sunrm(bytes: &[u8], opts: &Options) -> DecodeResult {
    const HLEN: usize = 4;
    if bytes.len() < HLEN {
        return DecodeResult::More(None);
    }
    let plen = (read_be(&bytes[..HLEN]) as u32 & 0x7fff_ffff) as usize;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(verdict, 0)
}

fn parse_asn1(bytes: &[u8], opts: &Options) -> DecodeResult {
    let n = bytes.len();
    if n < 2 {
        return DecodeResult::More(None);
    }
    let mut tptr = 0usize;
    let mut nn = n - 1;
    if (bytes[tptr] & 0x1f) == 0x1f {
        tptr += 1;
        while nn != 0 && (bytes[tptr] & 0x80) == 0x80 {
            tptr += 1;
            nn -= 1;
        }
        if nn < 2 {
            return DecodeResult::More(None);
        }
        tptr += 1;
        nn -= 1;
    } else {
        tptr += 1;
    }
    let length = (bytes[tptr] & 0x7f) as usize;
    let plen = if (bytes[tptr] & 0x80) == 0x80 {
        tptr += 1;
        nn -= 1;
        if nn < length {
            return DecodeResult::More(None);
        }
        match length {
            0 => 0,
            1..=4 => {
                let p = read_be(&bytes[tptr..tptr + length]);
                tptr += length;
                p
            }
            _ => return DecodeResult::Invalid,
        }
    } else {
        tptr += 1;
        length
    };
    let verdict = remain(n, tptr, plen, opts.packet_size);
    finish_as_is(verdict, 0)
}

fn parse_cdr(bytes: &[u8], opts: &Options) -> DecodeResult {
    const HLEN: usize = 12;
    if bytes.len() < HLEN {
        return DecodeResult::More(None);
    }
    if &bytes[..4] != b"GIOP" {
        return DecodeResult::Invalid;
    }
    let little = bytes[6] & 0x01 != 0;
    let size = &bytes[8..12];
    let plen = if little {
        u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize
    } else {
        u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize
    };
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(verdict, 0)
}

fn parse_fcgi(bytes: &[u8], opts: &Options) -> DecodeResult {
    const HLEN: usize = 8;
    if bytes.len() < HLEN {
        return DecodeResult::More(None);
    }
    if bytes[0] != 1 {
        return DecodeResult::Invalid;
    }
    let content_len = ((bytes[4] as usize) << 8) | bytes[5] as usize;
    let padding = bytes[6] as usize;
    let plen = content_len + padding;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(verdict, padding)
}

fn parse_tpkt(bytes: &[u8], opts: &Options) -> DecodeResult {
    const HLEN: usize = 4;
    const TPKT_VRSN: u8 = 3;
    if bytes.len() < HLEN {
        return DecodeResult::More(None);
    }
    if bytes[0] != TPKT_VRSN {
        return DecodeResult::Invalid;
    }
    let total = ((bytes[2] as usize) << 8) | bytes[3] as usize;
    if total < HLEN {
        return DecodeResult::Invalid;
    }
    let plen = total - HLEN;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(verdict, 0)
}

fn parse_ssl_tls(bytes: &[u8], opts: &Options) -> DecodeResult {
    const HEADER: usize = 5;
    if bytes.len() < HEADER {
        return DecodeResult::More(None);
    }
    let ssl_v2_hello = bytes[0] & 0x80 != 0 && bytes[2] == 1;
    let body_len = if ssl_v2_hello {
        let record_len = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]) & 0x7fff);
        let Some(body_len) = record_len.checked_sub(3) else {
            return DecodeResult::Invalid;
        };
        body_len
    } else {
        usize::from(u16::from_be_bytes([bytes[3], bytes[4]]))
    };
    let total = match remain(bytes.len(), HEADER, body_len, opts.packet_size) {
        LengthVerdict::Error => return DecodeResult::Invalid,
        LengthVerdict::More(total) => return DecodeResult::More(total),
        LengthVerdict::Complete(total) => total,
    };
    let (content_type, major, minor, payload) = if ssl_v2_hello {
        let handshake_len = total - 3;
        let mut payload = Vec::with_capacity(handshake_len + 4);
        payload.push(1);
        payload.extend_from_slice(&[
            ((handshake_len >> 16) & 0xff) as u8,
            ((handshake_len >> 8) & 0xff) as u8,
            (handshake_len & 0xff) as u8,
        ]);
        payload.extend_from_slice(&bytes[3..total]);
        (22, bytes[3], bytes[4], ByteSlice::Owned(payload))
    } else {
        (
            bytes[0],
            bytes[1],
            bytes[2],
            ByteSlice::InputRange {
                start: HEADER,
                len: total - HEADER,
            },
        )
    };
    DecodeResult::Ok {
        packet: DecodedPacket::SslTls {
            content_type,
            version: (major, minor),
            payload,
        },
        rest_offset: total,
    }
}

fn parse_line(bytes: &[u8], opts: &Options) -> DecodeResult {
    let n = bytes.len();
    let trunc = opts.line_length;
    let max = opts.packet_size;

    // Only the capped prefix can hold an admitted delimiter: a delimiter
    // at or past the cap exceeds `max` either way, so the scan stops at
    // the cap and the delimiter-free rejection below applies without
    // walking the rest of the buffer. An admitted line therefore never
    // exceeds `max` (`nl_pos + 1 <= max` by construction).
    let search_end = max.map_or(n, |m| n.min(m));
    let Some(nl_pos) = bytes[..search_end]
        .iter()
        .position(|&b| b == opts.delimiter)
    else {
        if let Some(m) = max
            && n > m
        {
            return DecodeResult::Invalid;
        }
        if let Some(t) = trunc
            && n >= t
        {
            return DecodeResult::Ok {
                packet: DecodedPacket::Binary(ByteSlice::InputRange { start: 0, len: t }),
                rest_offset: t,
            };
        }
        return DecodeResult::More(None);
    };

    let len = nl_pos + 1;
    let take = match trunc {
        Some(t) if len > t => t,
        _ => len,
    };
    DecodeResult::Ok {
        packet: DecodedPacket::Binary(ByteSlice::InputRange {
            start: 0,
            len: take,
        }),
        rest_offset: take,
    }
}

static KNOWN_HTTP_METHODS: &[&str] = &["OPTIONS", "GET", "HEAD", "POST", "PUT", "DELETE", "TRACE"];

const HTTP_MAX_NAME_LEN: usize = 50;

static KNOWN_HTTP_HEADERS: &[&str] = &[
    "Cache-Control",
    "Connection",
    "Date",
    "Pragma",
    "Transfer-Encoding",
    "Upgrade",
    "Via",
    "Accept",
    "Accept-Charset",
    "Accept-Encoding",
    "Accept-Language",
    "Authorization",
    "From",
    "Host",
    "If-Modified-Since",
    "If-Match",
    "If-None-Match",
    "If-Range",
    "If-Unmodified-Since",
    "Max-Forwards",
    "Proxy-Authorization",
    "Range",
    "Referer",
    "User-Agent",
    "Age",
    "Location",
    "Proxy-Authenticate",
    "Public",
    "Retry-After",
    "Server",
    "Vary",
    "Warning",
    "Www-Authenticate",
    "Allow",
    "Content-Base",
    "Content-Encoding",
    "Content-Language",
    "Content-Length",
    "Content-Location",
    "Content-Md5",
    "Content-Range",
    "Content-Type",
    "Etag",
    "Expires",
    "Last-Modified",
    "Accept-Ranges",
    "Set-Cookie",
    "Set-Cookie2",
    "X-Forwarded-For",
    "Cookie",
    "Keep-Alive",
    "Proxy-Connection",
];

fn http_header_title_case(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    let mut after_dash = true;
    for &b in name {
        if after_dash {
            out.push(b.to_ascii_uppercase());
            after_dash = false;
        } else {
            out.push(b.to_ascii_lowercase());
            if b == b'-' {
                after_dash = true;
            }
        }
    }
    out
}

fn lookup_known_header(name: &[u8]) -> Option<(u8, &'static str)> {
    KNOWN_HTTP_HEADERS
        .iter()
        .enumerate()
        .find(|&(_, s)| s.as_bytes().eq_ignore_ascii_case(name))
        .map(|(i, &s)| ((i + 1) as u8, s))
}

#[derive(Clone, Copy)]
enum HttpLineStop {
    More,
    Invalid,
}

impl HttpLineStop {
    fn into_result(self) -> DecodeResult {
        match self {
            Self::More => DecodeResult::More(None),
            Self::Invalid => DecodeResult::Invalid,
        }
    }
}

fn http_line_length(bytes: &[u8], opts: &Options, in_headers: bool) -> Result<usize, HttpLineStop> {
    let n = bytes.len();
    if bytes == b"\n" || bytes == b"\r\n" {
        return Ok(n);
    }
    let max_plen = http_effective_max(opts);
    // Only the capped prefix can hold an admitted `\n`: a line break at
    // or past the cap exceeds `max_plen` either way, so the scan stops
    // at the cap and the delimiter-free rejection below applies without
    // walking the rest of the buffer. An admitted line therefore never
    // exceeds `max_plen` (`from + rel + 1 <= max_plen` by construction).
    let search_end = max_plen.map_or(n, |m| n.min(m));
    let mut search_from = 0;
    loop {
        let from = search_from.min(search_end);
        let Some(rel) = bytes[from..search_end].iter().position(|&b| b == b'\n') else {
            return match max_plen {
                Some(m) if n >= m => Err(HttpLineStop::Invalid),
                _ => Err(HttpLineStop::More),
            };
        };
        let plen = from + rel + 1;
        if !in_headers {
            return Ok(plen);
        }
        if plen == n {
            return Err(HttpLineStop::More);
        }
        if is_sp(bytes[plen]) && plen > 2 {
            search_from = plen;
            continue;
        }
        return Ok(plen);
    }
}

fn parse_http_start_line(bytes: &[u8], opts: &Options, binary_form: bool) -> DecodeResult {
    let packet_sz = match http_line_length(bytes, opts, false) {
        Ok(len) => len,
        Err(stop) => return stop.into_result(),
    };
    let line = &bytes[..packet_sz];
    let packet = parse_http_request_or_response(bytes, line, binary_form);
    DecodeResult::Ok {
        packet,
        rest_offset: packet_sz,
    }
}

fn parse_http_request_or_response(source: &[u8], line: &[u8], binary_form: bool) -> DecodedPacket {
    let body = http_strip_eol(line);
    if body.len() >= 5 && &body[..5] == b"HTTP/" {
        if let Some(resp) = parse_status_line(source, body, binary_form) {
            return resp;
        }
        return DecodedPacket::HttpError(HttpString::from_subslice(source, line, binary_form));
    }
    parse_request_line(source, body, binary_form).unwrap_or_else(|| {
        DecodedPacket::HttpError(HttpString::from_subslice(source, line, binary_form))
    })
}

fn parse_status_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<DecodedPacket> {
    let mut p = 5;
    let major = scan_digits(body, &mut p)?;
    if p >= body.len() || body[p] != b'.' {
        return None;
    }
    p += 1;
    let minor = scan_digits(body, &mut p)?;
    if !skip_sp_required(body, &mut p) {
        return None;
    }
    let status = scan_int(body, &mut p);
    let before = p;
    skip_sp(body, &mut p);
    if p == before && p < body.len() {
        return None;
    }
    let phrase = &body[p..];
    Some(DecodedPacket::HttpResponse {
        version: (major, minor),
        status,
        phrase: HttpString::from_subslice(source, phrase, binary_form),
    })
}

fn parse_request_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<DecodedPacket> {
    let mut p = 0;
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let method_bytes = &body[..p];
    if method_bytes.is_empty() || p >= body.len() || !is_sp(body[p]) {
        return None;
    }
    skip_sp(body, &mut p);
    let uri_start = p;
    while p < body.len() && !is_sp(body[p]) {
        p += 1;
    }
    let uri_bytes = &body[uri_start..p];
    if uri_bytes.is_empty() {
        return None;
    }
    skip_sp(body, &mut p);

    // Resolve the version before materializing a custom method name, so a
    // rejected request line discards only the parse, not a built value.
    let version = if p >= body.len() {
        (0, 9)
    } else {
        if body.len() - p < 8 || &body[p..p + 5] != b"HTTP/" {
            return None;
        }
        p += 5;
        let major = scan_digits(body, &mut p)?;
        if p >= body.len() || body[p] != b'.' {
            return None;
        }
        p += 1;
        let minor = scan_digits(body, &mut p)?;
        (major, minor)
    };

    let method = if let Some(&known) = KNOWN_HTTP_METHODS
        .iter()
        .find(|&&m| m.as_bytes() == method_bytes)
    {
        HttpMethod::Known(Atom::from_static(known))
    } else {
        HttpMethod::Custom(HttpString::from_subslice(source, method_bytes, binary_form))
    };

    let uri = parse_request_target(source, uri_bytes, binary_form);
    Some(DecodedPacket::HttpRequest {
        method,
        uri,
        version,
    })
}

fn parse_request_target(source: &[u8], target: &[u8], binary_form: bool) -> HttpUri {
    if target == b"*" {
        return HttpUri::Star;
    }
    if target.len() <= 1 || target[0] == b'/' {
        return HttpUri::AbsPath(HttpString::from_subslice(source, target, binary_form));
    }
    if target.len() >= 7 && target[..7].eq_ignore_ascii_case(b"http://") {
        return absolute_uri(source, Atom::from_static("http"), &target[7..], binary_form);
    }
    if target.len() >= 8 && target[..8].eq_ignore_ascii_case(b"https://") {
        return absolute_uri(
            source,
            Atom::from_static("https"),
            &target[8..],
            binary_form,
        );
    }
    match target.iter().position(|&b| b == b':') {
        Some(i) => HttpUri::Scheme {
            scheme: HttpString::from_subslice(source, &target[..i], binary_form),
            rest: HttpString::from_subslice(source, &target[i + 1..], binary_form),
        },
        None => HttpUri::String(HttpString::from_subslice(source, target, binary_form)),
    }
}

fn absolute_uri(source: &[u8], scheme: Atom, after: &[u8], binary_form: bool) -> HttpUri {
    let path_start = after.iter().position(|&b| b == b'/').unwrap_or(after.len());
    let authority = &after[..path_start];
    let path = if path_start < after.len() {
        HttpString::from_subslice(source, &after[path_start..], binary_form)
    } else if binary_form {
        HttpString::Binary(b"/".to_vec())
    } else {
        HttpString::Charlist(b"/".to_vec())
    };
    let colon = authority.iter().position(|&b| b == b':');
    let closing_bracket = authority.iter().position(|&b| b == b']');
    let (host_bytes, port_bytes) = match (colon, closing_bracket) {
        (Some(_), Some(close)) if authority.first() == Some(&b'[') => {
            let end = close + 1;
            let port = if authority.get(end) == Some(&b':') {
                Some(&authority[end + 1..])
            } else {
                None
            };
            (&authority[..end], port)
        }
        (Some(colon), _) => (&authority[..colon], Some(&authority[colon + 1..])),
        (None, _) => (authority, None),
    };
    let port = port_bytes.and_then(|bytes| {
        let mut p = 0;
        let parsed = scan_int(bytes, &mut p);
        (p == bytes.len() && parsed != 0).then_some(parsed)
    });
    HttpUri::AbsoluteUri {
        scheme,
        host: HttpString::from_subslice(source, host_bytes, binary_form),
        port,
        path,
    }
}

fn parse_http_header(bytes: &[u8], opts: &Options, binary_form: bool) -> DecodeResult {
    let packet_sz = match http_line_length(bytes, opts, true) {
        Ok(len) => len,
        Err(stop) => return stop.into_result(),
    };
    let line = &bytes[..packet_sz];
    let body = http_strip_eol(line);
    if body.is_empty() {
        return DecodeResult::Ok {
            packet: DecodedPacket::HttpEoh,
            rest_offset: packet_sz,
        };
    }

    let mut p = 0;
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let raw_name = &body[..p];
    if p >= body.len() || body[p] != b':' {
        return DecodeResult::Ok {
            packet: DecodedPacket::HttpError(HttpString::from_subslice(bytes, line, binary_form)),
            rest_offset: packet_sz,
        };
    }
    p += 1;
    skip_sp(body, &mut p);
    let raw_value = &body[p..];

    let known = if raw_name.len() <= HTTP_MAX_NAME_LEN {
        lookup_known_header(raw_name)
    } else {
        None
    };
    let (bit, name) = match known {
        Some((idx, canonical)) => (idx, HttpHeaderName::Known(Atom::from_static(canonical))),
        None if raw_name.len() > HTTP_MAX_NAME_LEN => (
            0,
            HttpHeaderName::Custom(HttpString::from_subslice(bytes, raw_name, binary_form)),
        ),
        None => {
            let title_cased = http_header_title_case(raw_name);
            let s = if binary_form {
                HttpString::Binary(title_cased)
            } else {
                HttpString::Charlist(title_cased)
            };
            (0, HttpHeaderName::Custom(s))
        }
    };

    DecodeResult::Ok {
        packet: DecodedPacket::HttpHeader {
            bit,
            name,
            original_name: HttpString::from_subslice(bytes, raw_name, binary_form),
            value: HttpString::from_subslice(bytes, raw_value, binary_form),
        },
        rest_offset: packet_sz,
    }
}

fn http_effective_max(opts: &Options) -> Option<usize> {
    opts.packet_size.or(opts.line_length)
}

fn http_strip_eol(line: &[u8]) -> &[u8] {
    let n = line.len();
    if n >= 2 && line[n - 2] == b'\r' && line[n - 1] == b'\n' {
        &line[..n - 2]
    } else if n >= 1 && line[n - 1] == b'\n' {
        &line[..n - 1]
    } else {
        line
    }
}

fn is_tspecial(c: u8) -> bool {
    if c <= 32 || c >= 127 {
        return true;
    }
    matches!(
        c,
        b'(' | b')'
            | b'<'
            | b'>'
            | b'@'
            | b','
            | b';'
            | b':'
            | b'\\'
            | b'"'
            | b'/'
            | b'['
            | b']'
            | b'?'
            | b'='
            | b'{'
            | b'}'
            | b' '
            | b'\t'
    )
}

fn is_sp(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

fn skip_sp(body: &[u8], p: &mut usize) {
    while *p < body.len() && is_sp(body[*p]) {
        *p += 1;
    }
}

fn skip_sp_required(body: &[u8], p: &mut usize) -> bool {
    let start = *p;
    skip_sp(body, p);
    *p > start
}

fn scan_digits(body: &[u8], p: &mut usize) -> Option<i32> {
    let start = *p;
    let val = scan_int(body, p);
    if *p == start { None } else { Some(val) }
}

fn scan_int(body: &[u8], p: &mut usize) -> i32 {
    let mut val: i32 = 0;
    while *p < body.len() && body[*p].is_ascii_digit() {
        val = val
            .wrapping_mul(10)
            .wrapping_add(i32::from(body[*p] - b'0'));
        *p += 1;
    }
    val
}

fn read_be(bytes: &[u8]) -> usize {
    let mut v: usize = 0;
    for &b in bytes {
        v = (v << 8) | b as usize;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Options {
        Options::default()
    }

    fn sized(packet_size: usize) -> Options {
        Options {
            packet_size: Some(packet_size),
            ..opts()
        }
    }

    fn truncated(line_length: usize) -> Options {
        Options {
            line_length: Some(line_length),
            ..opts()
        }
    }

    fn decode(ptype: PacketType, input: &[u8], opts: &Options) -> PacketValue {
        fn resolve(value: PacketValue, input: &[u8]) -> PacketValue {
            match value {
                PacketValue::InputRange { start, len } => {
                    PacketValue::Binary(input[start..start + len].to_vec())
                }
                PacketValue::Tuple(items) => {
                    PacketValue::Tuple(items.into_iter().map(|v| resolve(v, input)).collect())
                }
                other => other,
            }
        }
        resolve(parse_packet(ptype, input, opts), input)
    }

    fn atom(name: &str) -> PacketValue {
        PacketValue::Atom(Atom::known(name))
    }

    fn bin(bytes: &[u8]) -> PacketValue {
        PacketValue::Binary(bytes.to_vec())
    }

    fn list(bytes: &[u8]) -> PacketValue {
        PacketValue::ByteList(bytes.to_vec())
    }

    fn int(n: i64) -> PacketValue {
        PacketValue::Integer(n)
    }

    fn tuple(items: Vec<PacketValue>) -> PacketValue {
        PacketValue::Tuple(items)
    }

    fn ok(packet: PacketValue, rest: &[u8]) -> PacketValue {
        tuple(vec![atom("ok"), packet, bin(rest)])
    }

    fn ok_bin(body: &[u8], rest: &[u8]) -> PacketValue {
        ok(bin(body), rest)
    }

    fn more(total: i64) -> PacketValue {
        tuple(vec![atom("more"), int(total)])
    }

    fn more_unknown() -> PacketValue {
        tuple(vec![atom("more"), atom("undefined")])
    }

    fn invalid() -> PacketValue {
        tuple(vec![atom("error"), atom("invalid")])
    }

    #[test]
    fn raw_takes_the_whole_buffer() {
        assert_eq!(decode(PacketType::Raw, b"", &opts()), more_unknown());
        assert_eq!(
            decode(PacketType::Raw, b"abc", &opts()),
            ok_bin(b"abc", b"")
        );
        assert_eq!(
            decode(PacketType::Raw, b"abc", &sized(1)),
            ok_bin(b"abc", b"")
        );
    }

    #[test]
    fn sized_headers_are_stripped_from_the_body() {
        let one = PacketType::Sized1;
        assert_eq!(decode(one, b"", &opts()), more_unknown());
        assert_eq!(decode(one, b"\x03ab", &opts()), more(4));
        assert_eq!(decode(one, b"\x03abcd", &opts()), ok_bin(b"abc", b"d"));
        assert_eq!(decode(one, b"\x00x", &opts()), ok_bin(b"", b"x"));

        let two = PacketType::Sized2;
        assert_eq!(decode(two, b"\x00", &opts()), more_unknown());
        assert_eq!(decode(two, b"\x01\x00", &opts()), more(258));
        assert_eq!(decode(two, b"\x00\x02hi!", &opts()), ok_bin(b"hi", b"!"));

        let four = PacketType::Sized4;
        assert_eq!(decode(four, b"\x00\x00\x00", &opts()), more_unknown());
        assert_eq!(decode(four, b"\x00\x00\x00\x02h", &opts()), more(6));
        assert_eq!(
            decode(four, b"\x00\x00\x00\x02hiXY", &opts()),
            ok_bin(b"hi", b"XY")
        );
    }

    #[test]
    fn packet_size_limits_the_declared_body() {
        let two = PacketType::Sized2;
        assert_eq!(decode(two, b"\x00\x03abc", &sized(3)), ok_bin(b"abc", b""));
        assert_eq!(decode(two, b"\x00\x04abcd", &sized(3)), invalid());
        assert_eq!(decode(two, b"\x00\x04", &sized(3)), invalid());
    }

    #[test]
    fn a_total_past_int_max_is_invalid() {
        let four = PacketType::Sized4;
        assert_eq!(
            decode(four, &[0x7f, 0xff, 0xff, 0xfb], &opts()),
            more(0x7fff_ffff)
        );
        assert_eq!(decode(four, &[0x7f, 0xff, 0xff, 0xfc], &opts()), invalid());
        assert_eq!(decode(four, &[0xff; 4], &opts()), invalid());
        let sunrm = PacketType::SunRm;
        assert_eq!(
            decode(sunrm, &[0x7f, 0xff, 0xff, 0xfb], &opts()),
            more(0x7fff_ffff)
        );
        assert_eq!(decode(sunrm, &[0xff; 4], &opts()), invalid());
        let cdr = |size: [u8; 4]| {
            let mut head = b"GIOP\x01\x02\x00\x00".to_vec();
            head.extend_from_slice(&size);
            decode(PacketType::Cdr, &head, &opts())
        };
        assert_eq!(cdr([0x7f, 0xff, 0xff, 0xf3]), more(0x7fff_ffff));
        assert_eq!(cdr([0x7f, 0xff, 0xff, 0xf4]), invalid());
        let asn1 = PacketType::Asn1;
        assert_eq!(
            decode(asn1, &[0x30, 0x84, 0x7f, 0xff, 0xff, 0xf9], &opts()),
            more(0x7fff_ffff)
        );
        assert_eq!(
            decode(asn1, &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff], &opts()),
            invalid()
        );
    }

    // On a 32-bit target usize::MAX fits i64 and the conversion below
    // succeeds, so the panic contract is only observable on 64-bit
    // targets.
    #[test]
    #[cfg(target_pointer_width = "64")]
    #[should_panic(expected = "packet length exceeds the i64 PacketValue field")]
    fn a_caller_built_more_past_i64_does_not_project_as_a_negative_length() {
        // decode_packet caps its totals at i32::MAX; this exercises the
        // projection of a caller-built More carrying usize::MAX, which
        // must fail loudly instead of wrapping to a negative length.
        let _ = DecodeResult::More(Some(usize::MAX)).into_packet_value(&[]);
    }

    #[test]
    fn asn1_returns_the_whole_tlv() {
        let asn1 = PacketType::Asn1;
        assert_eq!(decode(asn1, b"\x30", &opts()), more_unknown());
        assert_eq!(decode(asn1, b"\x30\x03ab", &opts()), more(5));
        assert_eq!(
            decode(asn1, b"\x30\x03abcX", &opts()),
            ok_bin(b"\x30\x03abc", b"X")
        );
        assert_eq!(decode(asn1, b"\x30\x82\x00", &opts()), more_unknown());
        assert_eq!(
            decode(asn1, b"\x30\x81\x02hi", &opts()),
            ok_bin(b"\x30\x81\x02hi", b"")
        );
        assert_eq!(decode(asn1, b"\x30\x80", &opts()), ok_bin(b"\x30\x80", b""));
        assert_eq!(
            decode(asn1, b"\x30\x85\x00\x00\x00\x00\x01", &opts()),
            invalid()
        );
        assert_eq!(decode(asn1, b"\x1f\x81", &opts()), more_unknown());
        assert_eq!(
            decode(asn1, b"\x1f\x81\x01\x01zy", &opts()),
            ok_bin(b"\x1f\x81\x01\x01z", b"y")
        );
        assert_eq!(decode(asn1, b"\x30\x03abc", &sized(2)), invalid());
    }

    #[test]
    fn sunrm_masks_the_record_marker_and_keeps_the_header() {
        let sunrm = PacketType::SunRm;
        assert_eq!(decode(sunrm, b"\x00\x00", &opts()), more_unknown());
        assert_eq!(decode(sunrm, b"\x00\x00\x00\x03ab", &opts()), more(7));
        assert_eq!(
            decode(sunrm, b"\x80\x00\x00\x03abcX", &opts()),
            ok_bin(b"\x80\x00\x00\x03abc", b"X")
        );
        assert_eq!(decode(sunrm, b"\x00\x00\x00\x03abc", &sized(2)), invalid());
        assert_eq!(
            decode(sunrm, b"\x00\x00\x00\x03abc", &sized(3)),
            ok_bin(b"\x00\x00\x00\x03abc", b"")
        );
    }

    #[test]
    fn cdr_reads_the_size_in_the_flagged_byte_order() {
        let cdr = PacketType::Cdr;
        assert_eq!(
            decode(cdr, b"GIOP\x01\x02\x01\x00\x03", &opts()),
            more_unknown()
        );
        let big = b"GIOP\x01\x02\x00\x00\x00\x00\x00\x03abc";
        assert_eq!(
            decode(cdr, &[&big[..], b"X"].concat(), &opts()),
            ok_bin(big, b"X")
        );
        let little = b"GIOP\x01\x02\x01\x00\x03\x00\x00\x00abc";
        assert_eq!(decode(cdr, little, &opts()), ok_bin(little, b""));
        assert_eq!(decode(cdr, &little[..14], &opts()), more(15));
        assert_eq!(decode(cdr, little, &sized(2)), invalid());
        assert_eq!(
            decode(cdr, b"GIOX\x01\x02\x01\x00\x03\x00\x00\x00abc", &opts()),
            invalid()
        );
    }

    #[test]
    fn fcgi_strips_the_padding_but_not_the_header() {
        let fcgi = PacketType::Fcgi;
        assert_eq!(decode(fcgi, b"\x01\x01\x00", &opts()), more_unknown());
        let record = b"\x01\x01\x00\x01\x00\x03\x02\x00abcpp";
        assert_eq!(
            decode(fcgi, &[&record[..], b"rest"].concat(), &opts()),
            ok_bin(&record[..11], b"rest")
        );
        assert_eq!(decode(fcgi, &record[..12], &opts()), more(13));
        assert_eq!(decode(fcgi, record, &sized(4)), invalid());
        assert_eq!(decode(fcgi, record, &sized(5)), ok_bin(&record[..11], b""));
        assert_eq!(
            decode(fcgi, b"\x02\x01\x00\x01\x00\x03\x02\x00abcpp", &opts()),
            invalid()
        );
    }

    #[test]
    fn tpkt_counts_the_header_in_its_length() {
        let tpkt = PacketType::Tpkt;
        assert_eq!(decode(tpkt, b"\x03\x00", &opts()), more_unknown());
        assert_eq!(decode(tpkt, b"\x03\x00\x00\x07ab", &opts()), more(7));
        assert_eq!(
            decode(tpkt, b"\x03\x00\x00\x07abcd", &opts()),
            ok_bin(b"\x03\x00\x00\x07abc", b"d")
        );
        assert_eq!(
            decode(tpkt, b"\x03\x00\x00\x04x", &opts()),
            ok_bin(b"\x03\x00\x00\x04", b"x")
        );
        assert_eq!(decode(tpkt, b"\x03\x00\x00\x03", &opts()), invalid());
        assert_eq!(decode(tpkt, b"\x02\x00\x00\x07abc", &opts()), invalid());
        assert_eq!(decode(tpkt, b"\x03\x00\x00\x07abcd", &sized(2)), invalid());
        assert_eq!(
            decode(tpkt, b"\x03\x00\x00\x07abcd", &sized(3)),
            ok_bin(b"\x03\x00\x00\x07abc", b"d")
        );
    }

    #[test]
    fn ssl_tls_decodes_a_record_or_an_ssl_v2_hello() {
        let tls = PacketType::SslTls;
        assert_eq!(decode(tls, b"\x16\x03\x01\x00", &opts()), more_unknown());
        assert_eq!(decode(tls, b"\x16\x03\x01\x00\x02h", &opts()), more(7));
        let record = |content_type: i64, major: i64, minor: i64, payload: &[u8]| {
            tuple(vec![
                atom("ssl_tls"),
                PacketValue::Nil,
                int(content_type),
                tuple(vec![int(major), int(minor)]),
                bin(payload),
            ])
        };
        assert_eq!(
            decode(tls, b"\x16\x03\x01\x00\x02hiX", &opts()),
            ok(record(22, 3, 1, b"hi"), b"X")
        );
        assert_eq!(
            decode(tls, b"\x80\x05\x01\x03\x00ab", &opts()),
            ok(record(22, 3, 0, b"\x01\x00\x00\x04\x03\x00ab"), b"")
        );
        assert_eq!(decode(tls, b"\x80\x02\x01\x03\x00", &opts()), invalid());
        assert_eq!(decode(tls, b"\x16\x03\x01\x00\x02hi", &sized(1)), invalid());
    }

    #[test]
    fn line_ends_at_the_delimiter_or_the_truncation_length() {
        let line = PacketType::Line;
        assert_eq!(decode(line, b"abc", &opts()), more_unknown());
        assert_eq!(decode(line, b"ab\ncd", &opts()), ok_bin(b"ab\n", b"cd"));
        assert_eq!(decode(line, b"abc", &truncated(3)), ok_bin(b"abc", b""));
        assert_eq!(
            decode(line, b"abcdef\n", &truncated(3)),
            ok_bin(b"abc", b"def\n")
        );
        assert_eq!(decode(line, b"ab", &truncated(3)), more_unknown());
        assert_eq!(decode(line, b"abcd\n", &sized(5)), ok_bin(b"abcd\n", b""));
        assert_eq!(decode(line, b"abcd\n", &sized(4)), invalid());
        assert_eq!(decode(line, b"abcde", &sized(4)), invalid());
        let both = Options {
            packet_size: Some(5),
            line_length: Some(3),
            delimiter: b'\n',
        };
        assert_eq!(decode(line, b"abcdef\n", &both), invalid());
        let pipe = Options {
            delimiter: b'|',
            ..opts()
        };
        assert_eq!(decode(line, b"ab|cd\n", &pipe), ok_bin(b"ab|", b"cd\n"));
    }

    #[test]
    fn line_mode_rejects_delimiter_free_buffers_over_the_cap() {
        let line = PacketType::Line;
        // Delimiter-free input past the cap is rejected without scanning
        // the whole buffer: only the capped prefix can hold an admitted
        // delimiter.
        let long = vec![b'x'; 1 << 20];
        assert_eq!(decode(line, &long, &sized(1)), invalid());
        // A delimiter sitting exactly at the cap stays admitted.
        assert_eq!(decode(line, b"ab\ncd", &sized(3)), ok_bin(b"ab\n", b"cd"));
        // The HTTP modes share the capped scan.
        assert_eq!(decode(PacketType::Http, &long, &sized(1)), invalid());
    }

    fn request(method: PacketValue, uri: PacketValue, version: (i64, i64)) -> PacketValue {
        tuple(vec![
            atom("http_request"),
            method,
            uri,
            tuple(vec![int(version.0), int(version.1)]),
        ])
    }

    fn uri(http_bin: &[u8]) -> PacketValue {
        let line = [b"GET ", http_bin, b" HTTP/1.1\r\n"].concat();
        let PacketValue::Tuple(mut parts) = decode(PacketType::HttpBin, &line, &opts()) else {
            panic!("no result tuple");
        };
        let PacketValue::Tuple(mut request) = parts.swap_remove(1) else {
            panic!("no request for {line:?}");
        };
        request.swap_remove(2)
    }

    fn absolute(scheme: &str, host: &[u8], port: PacketValue, path: &[u8]) -> PacketValue {
        tuple(vec![
            atom("absoluteURI"),
            atom(scheme),
            bin(host),
            port,
            bin(path),
        ])
    }

    #[test]
    fn http_request_lines() {
        let http_bin = PacketType::HttpBin;
        let abs_path = |path: &[u8]| tuple(vec![atom("abs_path"), bin(path)]);
        assert_eq!(
            decode(http_bin, b"GET /x HTTP/1.1\r\nHost", &opts()),
            ok(request(atom("GET"), abs_path(b"/x"), (1, 1)), b"Host")
        );
        assert_eq!(
            decode(http_bin, b"get / HTTP/1.0\n", &opts()),
            ok(request(bin(b"get"), abs_path(b"/"), (1, 0)), b"")
        );
        assert_eq!(
            decode(PacketType::Http, b"BREW /pot HTTP/1.1\r\n", &opts()),
            ok(
                request(
                    list(b"BREW"),
                    tuple(vec![atom("abs_path"), list(b"/pot")]),
                    (1, 1)
                ),
                b""
            )
        );
        assert_eq!(
            decode(http_bin, b"GET /\r\n", &opts()),
            ok(request(atom("GET"), abs_path(b"/"), (0, 9)), b"")
        );
        assert_eq!(
            decode(http_bin, b"GET / HTTP/1.1xyz\r\n", &opts()),
            ok(request(atom("GET"), abs_path(b"/"), (1, 1)), b"")
        );
        for bad in [
            &b"GET / HTTP/1\r\n"[..],
            b"GET  \r\n",
            b"GET / FTP/1.1\r\n",
            b" GET /\r\n",
        ] {
            assert_eq!(
                decode(http_bin, bad, &opts()),
                ok(tuple(vec![atom("http_error"), bin(bad)]), b""),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn http_request_targets() {
        assert_eq!(uri(b"*"), atom("*"));
        assert_eq!(uri(b"x"), tuple(vec![atom("abs_path"), bin(b"x")]));
        assert_eq!(uri(b"/a?b"), tuple(vec![atom("abs_path"), bin(b"/a?b")]));
        assert_eq!(
            uri(b"HTTP://h:81/p"),
            absolute("http", b"h", int(81), b"/p")
        );
        assert_eq!(
            uri(b"https://h"),
            absolute("https", b"h", atom("undefined"), b"/")
        );
        assert_eq!(
            uri(b"http://[::1]:4000/"),
            absolute("http", b"[::1]", int(4000), b"/")
        );
        assert_eq!(
            uri(b"http://[::1]:80:90/"),
            absolute("http", b"[::1]", atom("undefined"), b"/")
        );
        assert_eq!(
            uri(b"urn:a:b"),
            tuple(vec![atom("scheme"), bin(b"urn"), bin(b"a:b")])
        );
        assert_eq!(uri(b"plain"), bin(b"plain"));
    }

    #[test]
    fn http_ports_are_c_ints_of_digits_only() {
        let port = |authority: &[u8]| {
            let PacketValue::Tuple(parts) = uri(&[b"http://", authority, b"/"].concat()) else {
                panic!("not an absolute URI");
            };
            parts.into_iter().nth(3)
        };
        assert_eq!(port(b"h:+80"), Some(atom("undefined")));
        assert_eq!(port(b"h:80x"), Some(atom("undefined")));
        assert_eq!(port(b"h:"), Some(atom("undefined")));
        assert_eq!(port(b"h:0"), Some(atom("undefined")));
        assert_eq!(port(b"h:0080"), Some(int(80)));
        assert_eq!(port(b"h:4294967376"), Some(int(80)));
        assert_eq!(port(b"h:2147483648"), Some(int(-2_147_483_648)));
    }

    #[test]
    fn http_status_lines() {
        let http_bin = PacketType::HttpBin;
        let response = |version: (i64, i64), status: i64, phrase: &[u8]| {
            tuple(vec![
                atom("http_response"),
                tuple(vec![int(version.0), int(version.1)]),
                int(status),
                bin(phrase),
            ])
        };
        assert_eq!(
            decode(http_bin, b"HTTP/1.1 200 OK\r\n", &opts()),
            ok(response((1, 1), 200, b"OK"), b"")
        );
        assert_eq!(
            decode(http_bin, b"HTTP/1.0 404\r\n", &opts()),
            ok(response((1, 0), 404, b""), b"")
        );
        assert_eq!(
            decode(http_bin, b"HTTP/2147483648.1 200 OK\r\n", &opts()),
            ok(response((-2_147_483_648, 1), 200, b"OK"), b"")
        );
        assert_eq!(
            decode(http_bin, b"HTTP/1.1 4294967297 OK\r\n", &opts()),
            ok(response((1, 1), 1, b"OK"), b"")
        );
        for bad in [
            &b"HTTP/1.1\r\n"[..],
            b"HTTP/1 200 OK\r\n",
            b"HTTP/1.1 200OK\r\n",
        ] {
            assert_eq!(
                decode(http_bin, bad, &opts()),
                ok(tuple(vec![atom("http_error"), bin(bad)]), b""),
                "{bad:?}"
            );
        }
        assert_eq!(
            decode(PacketType::Http, b"HTTP/1.1 200 OK\r\n", &opts()),
            ok(
                tuple(vec![
                    atom("http_response"),
                    tuple(vec![int(1), int(1)]),
                    int(200),
                    list(b"OK"),
                ]),
                b""
            )
        );
    }

    #[test]
    fn http_line_limits() {
        let http_bin = PacketType::HttpBin;
        assert_eq!(decode(http_bin, b"GET / HTTP/1.1", &opts()), more_unknown());
        assert_eq!(
            decode(http_bin, b"GET / HTTP/1.1\r\n", &sized(15)),
            invalid()
        );
        assert_eq!(decode(http_bin, b"GET / HTTP/1.1", &sized(14)), invalid());
        assert_eq!(
            decode(http_bin, b"GET / HTTP/1.1", &sized(15)),
            more_unknown()
        );
        assert_eq!(
            decode(http_bin, b"GET / HTTP/1.1\r\n", &truncated(15)),
            invalid()
        );
        let both = Options {
            packet_size: Some(16),
            line_length: Some(3),
            delimiter: b'\n',
        };
        assert!(matches!(
            decode(http_bin, b"GET / HTTP/1.1\r\n", &both),
            PacketValue::Tuple(t) if t[0] == atom("ok")
        ));
        let crlf = ok(tuple(vec![atom("http_error"), bin(b"\r\n")]), b"");
        assert_eq!(decode(http_bin, b"\r\n", &sized(1)), crlf);
        assert_eq!(decode(http_bin, b"\r\nX", &sized(1)), invalid());
        assert_eq!(
            decode(PacketType::HttphBin, b"\r\n", &sized(1)),
            ok(atom("http_eoh"), b"")
        );
    }

    fn header(bit: i64, name: PacketValue, oname: &[u8], value: &[u8]) -> PacketValue {
        tuple(vec![
            atom("http_header"),
            int(bit),
            name,
            bin(oname),
            bin(value),
        ])
    }

    #[test]
    fn http_headers() {
        let httph_bin = PacketType::HttphBin;
        assert_eq!(
            decode(httph_bin, b"content-length:  12 \r\n\r\n", &opts()),
            ok(
                header(38, atom("Content-Length"), b"content-length", b"12 "),
                b"\r\n"
            )
        );
        assert_eq!(
            decode(httph_bin, b"x-my-HEADER: v\r\n\r\n", &opts()),
            ok(
                header(0, bin(b"X-My-Header"), b"x-my-HEADER", b"v"),
                b"\r\n"
            )
        );
        assert_eq!(
            decode(httph_bin, b": foo\r\n\r\n", &opts()),
            ok(header(0, bin(b""), b"", b"foo"), b"\r\n")
        );
        assert_eq!(
            decode(httph_bin, b"Via: a\r\n b\r\nX", &opts()),
            ok(header(7, atom("Via"), b"Via", b"a\r\n b"), b"X")
        );
        assert_eq!(
            decode(PacketType::Httph, b"Foo: bar\r\n\r\n", &opts()),
            ok(
                tuple(vec![
                    atom("http_header"),
                    int(0),
                    list(b"Foo"),
                    list(b"Foo"),
                    list(b"bar")
                ]),
                b"\r\n"
            )
        );
        for bad in [&b"Foo\r\n"[..], b"Foo bar: x\r\n"] {
            assert_eq!(
                decode(httph_bin, &[bad, b"\r\n"].concat(), &opts()),
                ok(tuple(vec![atom("http_error"), bin(bad)]), b"\r\n"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn http_header_names_past_the_name_buffer_keep_their_case() {
        let at_limit = [b'a'; HTTP_MAX_NAME_LEN];
        let over = [b'a'; HTTP_MAX_NAME_LEN + 1];
        let line = |name: &[u8]| [name, b": v\r\n\r\n"].concat();
        let mut title = at_limit.to_vec();
        title[0] = b'A';
        assert_eq!(
            decode(PacketType::HttphBin, &line(&at_limit), &opts()),
            ok(header(0, bin(&title), &at_limit, b"v"), b"\r\n")
        );
        assert_eq!(
            decode(PacketType::HttphBin, &line(&over), &opts()),
            ok(header(0, bin(&over), &over, b"v"), b"\r\n")
        );
    }

    #[test]
    fn http_header_ends() {
        let httph_bin = PacketType::HttphBin;
        assert_eq!(
            decode(httph_bin, b"\r\n", &opts()),
            ok(atom("http_eoh"), b"")
        );
        assert_eq!(decode(httph_bin, b"\n", &opts()), ok(atom("http_eoh"), b""));
        assert_eq!(
            decode(httph_bin, b"\r\nGET", &opts()),
            ok(atom("http_eoh"), b"GET")
        );
        assert_eq!(decode(httph_bin, b"Host: x\r\n", &opts()), more_unknown());
        assert_eq!(decode(httph_bin, b"Host: x\r\n", &sized(8)), invalid());
        assert_eq!(decode(httph_bin, b"Host: x", &sized(7)), invalid());
        assert_eq!(
            decode(httph_bin, b"Host: x\r\nA", &sized(9)),
            ok(header(14, atom("Host"), b"Host", b"x"), b"A")
        );
    }

    #[test]
    fn packet_types_by_name_and_number() {
        const BY_NAME: &[(&str, PacketType)] = &[
            ("raw", PacketType::Raw),
            ("line", PacketType::Line),
            ("asn1", PacketType::Asn1),
            ("sunrm", PacketType::SunRm),
            ("cdr", PacketType::Cdr),
            ("fcgi", PacketType::Fcgi),
            ("tpkt", PacketType::Tpkt),
            ("ssl_tls", PacketType::SslTls),
            ("http", PacketType::Http),
            ("http_bin", PacketType::HttpBin),
            ("httph", PacketType::Httph),
            ("httph_bin", PacketType::HttphBin),
        ];
        for (name, expected) in BY_NAME {
            assert_eq!(PacketType::from_atom(name), Some(*expected), "{name}");
        }
        assert_eq!(PacketType::from_atom("asn2"), None);
        assert_eq!(PacketType::from_atom(""), None);

        const BY_NUMBER: &[(i64, PacketType)] = &[
            (0, PacketType::Raw),
            (1, PacketType::Sized1),
            (2, PacketType::Sized2),
            (4, PacketType::Sized4),
        ];
        for (number, expected) in BY_NUMBER {
            assert_eq!(PacketType::from_int(*number), Some(*expected), "{number}");
        }
        for number in [-1i64, 3, 5, 8] {
            assert_eq!(PacketType::from_int(number), None, "{number}");
        }
    }

    #[test]
    fn zero_copy_leaves_stay_input_ranges() {
        // Range provenance is part of the public contract: ranges index the
        // caller's buffer instead of owning bytes. The content-comparison
        // helpers resolve ranges, so pin the representation directly here.
        let record = b"\x01\x01\x00\x01\x00\x03\x02\x00abcpp";
        let DecodeResult::Ok {
            packet,
            rest_offset,
        } = decode_packet(PacketType::Fcgi, record, &opts())
        else {
            panic!("fcgi record must decode");
        };
        let DecodedPacket::Binary(ByteSlice::InputRange { start: 0, len: 11 }) = packet else {
            panic!("fcgi record must stay a zero-copy input range: {packet:?}");
        };
        assert_eq!(rest_offset, 13);

        let line = b"GET /healthz HTTP/1.1\r\nmore";
        let DecodeResult::Ok { packet, .. } = decode_packet(PacketType::HttpBin, line, &opts())
        else {
            panic!("http request must decode");
        };
        let DecodedPacket::HttpRequest {
            method,
            uri: HttpUri::AbsPath(HttpString::InputRange { start: 4, len: 8 }),
            ..
        } = packet
        else {
            panic!("http request must keep zero-copy strings: {packet:?}");
        };
        assert_eq!(method, HttpMethod::Known(Atom::from_static("GET")));
    }
}
