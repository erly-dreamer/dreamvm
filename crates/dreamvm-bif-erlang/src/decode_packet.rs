//! `erlang:decode_packet/3`: HTTP, line, and sized packet decoding.
//!
//! OTP exposes a BIF that parses out one "packet" from the head of a binary
//! buffer per protocol grammar. This module reproduces the OTP grammar for
//! all packet types OTP supports.
//!
//! ## Return shape
//!
//! `decode_packet(Type, Bin, Opts) -> {ok, Packet, Rest} | {more, Length}
//!  | {error, Reason}`
//!
//! - `Packet`: protocol-specific decoded term (or a plain binary for raw /
//!   sized / line / asn1 / sunrm / cdr / fcgi / tpkt types).
//! - `Rest`: the remaining buffer after the consumed packet.
//! - `{more, N}`: more bytes needed, where `N` is the projected total packet
//!   length when known (`packet_sz > bin_sz`), else the atom `undefined`
//!   (`packet_sz == 0`).
//! - `{error, invalid}`: a malformed packet. OTP returns `{error, invalid}`
//!   whenever the length or parse step fails.
//!
//! ## The two-phase OTP model
//!
//! OTP runs `packet_get_length` first to find the total packet length, then
//! (for a complete packet) `packet_parse` to decode the body. The length
//! function is the only place that consults `packet_size` / `line_length`;
//! the parse function only runs once the whole packet is present. This module
//! mirrors that split: each `parse_*` returns either a `{more,_}` / `{error,_}`
//! length verdict or a fully decoded `{ok, Packet, Rest}`.
//!
//! ## OTP semantics: `http` vs `http_bin`
//!
//! OTP's `packet_callback_args.string_as_bin` selects the string encoding used
//! by `http_bld_string`:
//!
//! - `http_bin` / `httph_bin` (`string_as_bin = 1`): unknown methods and all
//!   URI fields / header values / header onames emitted as **binaries**.
//! - `http` / `httph` (`string_as_bin = 0`): the same slots emitted as
//!   **charlists** (lists of integer codepoints).
//!
//! In both forms, well-known method names (OPTIONS GET HEAD POST PUT DELETE
//! TRACE, from `http_meth_strings[]` in `packet_parser.c:125-135`) are emitted
//! as **atoms**. Well-known header field names (the 52 entries in
//! `http_hdr_strings[]`) are also always emitted as atoms; for unknown header
//! names the encoding follows `string_as_bin`.

/// Parse bytes into source-free packet roles before either terminal builds.
pub fn parse_packet(ptype: PacketType, bytes: &[u8], opts: &Options) -> PacketValue {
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

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

/// Decoded `decode_packet/3` options.
///
/// OTP source: `erl_bif_port.c:1517-1547`. `packet_size` caps body length
/// (`max_plen`), `line_length` truncates over-long lines (`trunc_len`), and
/// `line_delimiter` overrides the `\n` line terminator (only valid for `line`).
pub struct Options {
    /// `max_plen`: packet body length cap. `None` = no limit (OTP `0`).
    pub packet_size: Option<usize>,
    /// `trunc_len`: line truncation length. `None` = no limit (OTP `0`).
    pub line_length: Option<usize>,
    /// `delimiter`: line terminator byte. Defaults to `\n`.
    pub delimiter: u8,
}

/// Detached packet-result tree shared by the raw and resident terminals.
///
/// HTTP byte strings use a flat byte-list role, so a long valid header does
/// not create a recursive owning cons chain before destination admission.
#[derive(Debug, PartialEq)]
pub enum PacketValue {
    /// An atom.
    Atom(erly_symbols::Atom),
    /// An integer.
    Integer(i64),
    /// A fresh binary.
    Binary(Vec<u8>),
    /// A sub-binary of the parsed input.
    InputRange {
        /// Offset into the input.
        start: usize,
        /// Length in bytes.
        len: usize,
    },
    /// A list of byte integers.
    ByteList(Vec<u8>),
    /// A tuple.
    Tuple(Vec<Self>),
    /// `[]`.
    Nil,
}

impl PacketValue {
    fn atom(value: erly_symbols::Atom) -> Self {
        Self::Atom(value)
    }

    fn int(value: i64) -> Self {
        Self::Integer(value)
    }

    fn binary(value: Vec<u8>) -> Self {
        Self::Binary(value)
    }

    fn input_range(start: usize, len: usize) -> Self {
        Self::InputRange { start, len }
    }

    /// Keep a source-relative range when OTP's callback builds a subbinary;
    /// use fresh bytes for transformed or literal protocol strings.
    fn binary_view(source: &[u8], bytes: &[u8]) -> Self {
        let source_start = source.as_ptr() as usize;
        let bytes_start = bytes.as_ptr() as usize;
        if let Some(start) = bytes_start.checked_sub(source_start)
            && let Some(end) = start.checked_add(bytes.len())
            && source.get(start..end) == Some(bytes)
        {
            return Self::input_range(start, bytes.len());
        }
        Self::binary(bytes.to_vec())
    }

    fn tuple(value: Vec<Self>) -> Self {
        Self::Tuple(value)
    }

    fn nil() -> Self {
        Self::Nil
    }
}

// ---------------------------------------------------------------------------
// PacketType -- closed enum of the supported types
// ---------------------------------------------------------------------------

/// The set of packet types supported by `erlang:decode_packet/3`.
///
/// OTP source: `erl_bif_port.c:decode_packet_3` switch on `BIF_ARG_1`.
/// The SSL/TLS packet form uses the same OTP packet callback as HTTP and is
/// exercised directly by `decode_packet_SUITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum PacketType {
    Raw,      // 0 or `raw`
    Sized1,   // 1
    Sized2,   // 2
    Sized4,   // 4
    SunRm,    // `sunrm` (4-byte length, high bit = record marker)
    Asn1,     // `asn1`
    Cdr,      // `cdr`
    Fcgi,     // `fcgi`
    Tpkt,     // `tpkt`
    SslTls,   // `ssl_tls`
    Line,     // `line`
    Http,     // `http`
    HttpBin,  // `http_bin`
    Httph,    // `httph`
    HttphBin, // `httph_bin`
}

impl PacketType {
    /// The packet type an atom names.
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

    /// The packet type an integer names.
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

// ---------------------------------------------------------------------------
// Length-verdict helper: mirror OTP's packet_get_length return contract.
// ---------------------------------------------------------------------------

/// OTP's `packet_get_length` returns: `> 0` total packet length, `0` need
/// more (unknown total), `< 0` error. This enum captures the same three
/// outcomes for the binary-header packet types so the body slice happens in
/// one shared place.
enum LengthVerdict {
    /// Full packet length known and `<= buffer`.
    Complete(usize),
    /// `{more, N}` -- total known (`> buffer`) or unknown (`None`).
    More(Option<usize>),
    /// `{error, invalid}`.
    Error,
}

/// Slice an "as is" packet (no special body parse: asn1/sunrm/cdr/fcgi/tpkt)
/// into the OTP `{ok, Body, Rest}` shape. `body_strip_tail` carves padding off
/// the body tail (FCGI); for the others it is zero and the body is the whole
/// packet. OTP source: `packet_get_body` (these types pass through "as is").
fn finish_as_is(bytes: &[u8], verdict: LengthVerdict, body_strip_tail: usize) -> PacketValue {
    match verdict {
        LengthVerdict::Error => error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => more_known(total),
        LengthVerdict::More(None) => more_undefined(),
        LengthVerdict::Complete(total) => {
            let body = &bytes[..total - body_strip_tail];
            let rest = &bytes[total..];
            ok_packet(PacketValue::binary_view(bytes, body), bytes, rest)
        }
    }
}

/// Apply OTP's `remain:` label: given header length and decoded body length,
/// produce a length verdict. `packet_size` caps the *body* length (`plen`),
/// not the total. The total is a C `int` there, so one past `INT_MAX` fails
/// the wrap-around guard. OTP source: `packet_parser.c` `remain:`.
fn remain(bytes_len: usize, hlen: usize, plen: usize, packet_size: Option<usize>) -> LengthVerdict {
    if let Some(max) = packet_size
        && plen > max
    {
        return LengthVerdict::Error;
    }
    let total = hlen + plen;
    if total > i32::MAX as usize {
        return LengthVerdict::Error;
    }
    if bytes_len < total {
        LengthVerdict::More(Some(total))
    } else {
        LengthVerdict::Complete(total)
    }
}

// ---------------------------------------------------------------------------
// raw (Type = 0 / `raw`)
// ---------------------------------------------------------------------------

/// Return the entire buffer as one packet.
///
/// OTP: `TCP_PB_RAW` -- if n == 0 return `{more, undefined}`, else return n.
/// OTP source: `packet_parser.c:packet_get_length`, `TCP_PB_RAW` branch.
fn parse_raw(bytes: &[u8]) -> PacketValue {
    if bytes.is_empty() {
        return more_undefined();
    }
    ok_packet(PacketValue::input_range(0, bytes.len()), bytes, b"")
}

// ---------------------------------------------------------------------------
// Sized (Type = 1 / 2 / 4)
// ---------------------------------------------------------------------------

/// Parse a length-prefixed packet: `[Header(hlen) | Body(plen)]`.
///
/// - `{more, undefined}` when fewer than `hlen` header bytes are present.
/// - `{more, hlen + plen}` when the full body isn't in the buffer.
/// - `{error, invalid}` when the body exceeds `packet_size`.
/// - `{ok, BodyBin, RestBin}` on success; the header prefix is stripped from
///   the body (OTP `packet_get_body`).
///
/// OTP source: `packet_parser.c:TCP_PB_1/2/4` + `remain:`; `packet_get_body`.
fn parse_sized(bytes: &[u8], hlen: usize, opts: &Options) -> PacketValue {
    if bytes.len() < hlen {
        return more_undefined();
    }
    let plen = read_be(&bytes[..hlen]);
    match remain(bytes.len(), hlen, plen, opts.packet_size) {
        LengthVerdict::Error => error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => more_known(total),
        LengthVerdict::More(None) => more_undefined(),
        LengthVerdict::Complete(total) => {
            // Sized types strip the header prefix from the body.
            let body = &bytes[hlen..total];
            let rest = &bytes[total..];
            ok_packet(PacketValue::binary_view(bytes, body), bytes, rest)
        }
    }
}

/// `sunrm` (Sun RPC record marking): 4-byte big-endian length whose top bit is
/// a record-end marker (masked off). The 4-byte header is *not* stripped from
/// the body -- OTP returns the whole packet "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_RM`.
fn parse_sunrm(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 4;
    if bytes.len() < HLEN {
        return more_undefined();
    }
    let plen = (read_be(&bytes[..HLEN]) as u32 & 0x7fff_ffff) as usize;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `asn1` BER: a tag byte (with a long-tag continuation form) followed by a
/// length field in short or long form. The full TLV is returned "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_ASN1`.
fn parse_asn1(bytes: &[u8], opts: &Options) -> PacketValue {
    let n = bytes.len();
    if n < 2 {
        return more_undefined();
    }
    // tptr indexes into bytes; nn counts bytes remaining from tptr (OTP nn).
    let mut tptr = 0usize;
    let mut nn = n - 1; // OTP: nn-- after consuming the first tag byte.
    // Long tag format: low 5 bits of the tag are all set.
    if (bytes[tptr] & 0x1f) == 0x1f {
        tptr += 1;
        while nn != 0 && (bytes[tptr] & 0x80) == 0x80 {
            tptr += 1;
            nn -= 1;
        }
        if nn < 2 {
            return more_undefined();
        }
        tptr += 1;
        nn -= 1;
    } else {
        tptr += 1;
    }
    // tptr now points at the length field; nn bytes remain from there.
    let length = (bytes[tptr] & 0x7f) as usize;
    let plen = if (bytes[tptr] & 0x80) == 0x80 {
        // Long length format: `length` big-endian length bytes follow.
        tptr += 1;
        nn -= 1;
        if nn < length {
            return more_undefined();
        }
        match length {
            0 => 0,
            1..=4 => {
                let p = read_be(&bytes[tptr..tptr + length]);
                tptr += length;
                p
            }
            _ => return error_tuple(atom_named("invalid")),
        }
    } else {
        tptr += 1;
        length
    };
    let hlen = tptr;
    let verdict = remain(n, hlen, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `cdr` (CORBA GIOP): a 12-byte header beginning with the `GIOP` magic, a
/// byte-order flag, and a 4-byte message size. The full message is returned
/// "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_CDR`, `struct cdr_head`.
fn parse_cdr(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 12; // sizeof(struct cdr_head)
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if &bytes[..4] != b"GIOP" {
        return error_tuple(atom_named("invalid"));
    }
    // struct cdr_head: magic[4], major, minor, flags, message_type, size[4].
    let little = bytes[6] & 0x01 != 0; // flags byte, bit 0 = byte ordering.
    let size = &bytes[8..12];
    let plen = if little {
        u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize
    } else {
        u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize
    };
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// `fcgi` (FastCGI): an 8-byte record header. The body length is the content
/// length plus padding; OTP strips the padding from the returned body but the
/// 8-byte header is *not* stripped.
///
/// OTP source: `packet_parser.c:TCP_PB_FCGI`, `struct fcgi_head`;
/// `packet_get_body` (FCGI strips `paddingLength` from the tail).
fn parse_fcgi(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 8; // sizeof(struct fcgi_head)
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if bytes[0] != 1 {
        // FCGI_VERSION_1
        return error_tuple(atom_named("invalid"));
    }
    let content_len = ((bytes[4] as usize) << 8) | bytes[5] as usize;
    let padding = bytes[6] as usize;
    let plen = content_len + padding;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, padding)
}

/// `tpkt` (RFC 1006): version byte (must be 3), reserved byte, then a 2-byte
/// big-endian total length (header included). The full TPKT is returned
/// "as is".
///
/// OTP source: `packet_parser.c:TCP_PB_TPKT`, `struct tpkt_head`.
fn parse_tpkt(bytes: &[u8], opts: &Options) -> PacketValue {
    const HLEN: usize = 4; // sizeof(struct tpkt_head)
    const TPKT_VRSN: u8 = 3;
    if bytes.len() < HLEN {
        return more_undefined();
    }
    if bytes[0] != TPKT_VRSN {
        return error_tuple(atom_named("invalid"));
    }
    // total = get_int16(packet_length); plen = total - hlen.
    let total = ((bytes[2] as usize) << 8) | bytes[3] as usize;
    if total < HLEN {
        // OTP computes plen = total - hlen as unsigned; an undersized total
        // wraps and trips the `remain:` wrap-around guard -> error.
        return error_tuple(atom_named("invalid"));
    }
    let plen = total - HLEN;
    let verdict = remain(bytes.len(), HLEN, plen, opts.packet_size);
    finish_as_is(bytes, verdict, 0)
}

/// Decode either an SSLv2 client hello or a five-byte TLS record header.
///
/// OTP source: `packet_parser.c` `TCP_PB_SSL_TLS` and `packet_parse_ssl`,
/// `erl_bif_port.c::ssl_tls_erl`. SSLv2 is rewritten into a handshake payload
/// with a four-byte handshake header, while TLS keeps the record body.
fn parse_ssl_tls(bytes: &[u8], opts: &Options) -> PacketValue {
    const HEADER: usize = 5;
    if bytes.len() < HEADER {
        return more_undefined();
    }
    let ssl_v2_hello = bytes[0] & 0x80 != 0 && bytes[2] == 1;
    let body_len = if ssl_v2_hello {
        let record_len = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]) & 0x7fff);
        let Some(body_len) = record_len.checked_sub(3) else {
            return error_tuple(atom_named("invalid"));
        };
        body_len
    } else {
        usize::from(u16::from_be_bytes([bytes[3], bytes[4]]))
    };
    let total = match remain(bytes.len(), HEADER, body_len, opts.packet_size) {
        LengthVerdict::Error => return error_tuple(atom_named("invalid")),
        LengthVerdict::More(Some(total)) => return more_known(total),
        LengthVerdict::More(None) => return more_undefined(),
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
        (22, bytes[3], bytes[4], payload)
    } else {
        (bytes[0], bytes[1], bytes[2], bytes[HEADER..total].to_vec())
    };
    let packet = PacketValue::tuple(vec![
        atom_named("ssl_tls"),
        PacketValue::nil(),
        PacketValue::int(i64::from(content_type)),
        PacketValue::tuple(vec![
            PacketValue::int(i64::from(major)),
            PacketValue::int(i64::from(minor)),
        ]),
        PacketValue::binary(payload),
    ]);
    ok_packet(packet, bytes, &bytes[total..])
}

// ---------------------------------------------------------------------------
// line (Type = `line`)
// ---------------------------------------------------------------------------

/// Return one delimiter-terminated line (delimiter included) as a packet.
///
/// - No delimiter found: if `packet_size` is set and `n > packet_size`,
///   `{error, invalid}`; else if `line_length` is set and `n >= line_length`,
///   return `line_length` bytes (a forced split with no delimiter); else
///   `{more, undefined}`.
/// - Delimiter found at `len`: `{error, invalid}` if `len > packet_size`;
///   truncate to `line_length` bytes if `len > line_length`; else `{ok, Line,
///   Rest}` with the delimiter included.
///
/// OTP source: `packet_parser.c:TCP_PB_LINE_LF`.
fn parse_line(bytes: &[u8], opts: &Options) -> PacketValue {
    let n = bytes.len();
    let trunc = opts.line_length;
    let max = opts.packet_size;

    let Some(nl_pos) = bytes.iter().position(|&b| b == opts.delimiter) else {
        if let Some(m) = max
            && n > m
        {
            return error_tuple(atom_named("invalid"));
        }
        if let Some(t) = trunc
            && n >= t
        {
            // Buffer reached the truncation length with no delimiter: split.
            let line = &bytes[..t];
            let rest = &bytes[t..];
            return ok_packet(PacketValue::binary_view(bytes, line), bytes, rest);
        }
        return more_undefined();
    };

    let len = nl_pos + 1; // delimiter included, per OTP TCP_PB_LINE_LF.
    if let Some(m) = max
        && len > m
    {
        return error_tuple(atom_named("invalid"));
    }
    let take = match trunc {
        Some(t) if len > t => t,
        _ => len,
    };
    let line = &bytes[..take];
    let rest = &bytes[take..];
    ok_packet(PacketValue::binary_view(bytes, line), bytes, rest)
}

// ---------------------------------------------------------------------------
// Known HTTP methods / header field names -- from packet_parser.c.
// ---------------------------------------------------------------------------

/// Well-known HTTP method names that OTP emits as atoms.
/// Matches `http_meth_strings[]` in `packet_parser.c:125-135` exactly.
static KNOWN_HTTP_METHODS: &[&str] = &["OPTIONS", "GET", "HEAD", "POST", "PUT", "DELETE", "TRACE"];

/// `HTTP_MAX_NAME_LEN`: the longest header name OTP title-cases and looks up.
const HTTP_MAX_NAME_LEN: usize = 50;

/// Well-known HTTP header field names that OTP emits as atoms.
/// Matches `http_hdr_strings[]` in `packet_parser.c` exactly.
/// The 1-based index into this array is the `bit` field in `http_header` tuples.
static KNOWN_HTTP_HEADERS: &[&str] = &[
    "Cache-Control",       // index 1
    "Connection",          // index 2
    "Date",                // index 3
    "Pragma",              // index 4
    "Transfer-Encoding",   // index 5
    "Upgrade",             // index 6
    "Via",                 // index 7
    "Accept",              // index 8
    "Accept-Charset",      // index 9
    "Accept-Encoding",     // index 10
    "Accept-Language",     // index 11
    "Authorization",       // index 12
    "From",                // index 13
    "Host",                // index 14
    "If-Modified-Since",   // index 15
    "If-Match",            // index 16
    "If-None-Match",       // index 17
    "If-Range",            // index 18
    "If-Unmodified-Since", // index 19
    "Max-Forwards",        // index 20
    "Proxy-Authorization", // index 21
    "Range",               // index 22
    "Referer",             // index 23
    "User-Agent",          // index 24
    "Age",                 // index 25
    "Location",            // index 26
    "Proxy-Authenticate",  // index 27
    "Public",              // index 28
    "Retry-After",         // index 29
    "Server",              // index 30
    "Vary",                // index 31
    "Warning",             // index 32
    "Www-Authenticate",    // index 33
    "Allow",               // index 34
    "Content-Base",        // index 35
    "Content-Encoding",    // index 36
    "Content-Language",    // index 37
    "Content-Length",      // index 38
    "Content-Location",    // index 39
    "Content-Md5",         // index 40
    "Content-Range",       // index 41
    "Content-Type",        // index 42
    "Etag",                // index 43
    "Expires",             // index 44
    "Last-Modified",       // index 45
    "Accept-Ranges",       // index 46
    "Set-Cookie",          // index 47
    "Set-Cookie2",         // index 48
    "X-Forwarded-For",     // index 49
    "Cookie",              // index 50
    "Keep-Alive",          // index 51
    "Proxy-Connection",    // index 52
];

/// Title-case an HTTP header name: first byte and every byte after a `-` are
/// uppercased (ASCII); all others are lowercased.
///
/// OTP applies this transform to the `Name` (3rd) element of
/// `{http_header, Bit, Name, Oname, Value}` for *unknown* headers
/// (`erl_bif_port.c` `http_header` branch, `packet_parser.c` `http_hdr_name`).
/// Known headers are returned as atoms (no transform needed).
/// The raw wire bytes go into `Oname` (4th element) unchanged.
///
/// Examples:
///   `"AB-CD"` -> `"Ab-Cd"`
///   `"x-custom-header"` -> `"X-Custom-Header"`
///   `"TE"` -> `"Te"`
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

/// Build a string term from raw bytes according to `binary_form`.
///
/// `binary_form` true (http_bin / httph_bin): `Repr::Binary`. false (http /
/// httph): a charlist. OTP's `http_bld_string` does the same switch
/// (`erl_bif_port.c:1275-1291`).
fn build_http_string(source: &[u8], bytes: &[u8], binary_form: bool) -> PacketValue {
    if binary_form {
        PacketValue::binary_view(source, bytes)
    } else {
        bytes_to_charlist(bytes)
    }
}

/// Convert a byte slice to an Erlang charlist (a proper list of small integers).
fn bytes_to_charlist(bytes: &[u8]) -> PacketValue {
    PacketValue::ByteList(bytes.to_vec())
}

/// Look up a header field name in the canonical `KNOWN_HTTP_HEADERS` table
/// using a case-insensitive ASCII comparison. Returns `Some((1-based index,
/// canonical name))` on a match, `None` otherwise.
///
/// OTP normalises to Title-Case before hashing; `eq_ignore_ascii_case` on the
/// raw bytes yields the same membership decision.
fn lookup_known_header(name: &[u8]) -> Option<(usize, &'static str)> {
    KNOWN_HTTP_HEADERS
        .iter()
        .enumerate()
        .find(|&(_, s)| s.as_bytes().eq_ignore_ascii_case(name))
        .map(|(i, &s)| (i + 1, s))
}

// ---------------------------------------------------------------------------
// HTTP start-line parser (Type = :http_bin / :http)
//
// OTP source: packet_parser.c:packet_parse_http (the `*statep == 0` branch).
// Two-phase: packet_get_length finds the line (terminated by `\n`), then the
// HTTP grammar runs over exactly that slice.
// ---------------------------------------------------------------------------

/// `packet_get_length` for the HTTP types: the length of the line at the head
/// of `bytes`, or the `{more, undefined}` / `{error, invalid}` verdict. A
/// header line (`in_headers`) is complete only once the byte after its newline
/// shows that no folded continuation (SP or TAB) follows. `line_length` stands
/// in for an unset `packet_size`, for backward compatibility.
///
/// A buffer that is exactly `\n` or `\r\n` is one packet in every state, with
/// no length check: it is the blank line that ends the headers, and nothing can
/// fold onto it.
///
/// OTP source: `packet_parser.c:packet_get_length`, `TCP_PB_HTTP*` branch.
fn http_line_length(bytes: &[u8], opts: &Options, in_headers: bool) -> Result<usize, PacketValue> {
    let n = bytes.len();
    if bytes == b"\n" || bytes == b"\r\n" {
        return Ok(n);
    }
    let max_plen = http_effective_max(opts);
    let checked = |plen: usize| match max_plen {
        Some(m) if plen > m => Err(error_tuple(atom_named("invalid"))),
        _ => Ok(plen),
    };
    let mut search_from = 0;
    loop {
        let Some(rel) = bytes[search_from..].iter().position(|&b| b == b'\n') else {
            return match max_plen {
                Some(m) if n >= m => Err(error_tuple(atom_named("invalid"))),
                _ => Err(more_undefined()),
            };
        };
        let plen = search_from + rel + 1;
        if !in_headers {
            return checked(plen);
        }
        if plen == n {
            // The newline is the last byte: a continuation may still follow.
            checked(plen)?;
            return Err(more_undefined());
        }
        if is_sp(bytes[plen]) && plen > 2 {
            search_from = plen;
            continue;
        }
        return checked(plen);
    }
}

fn parse_http_start_line(bytes: &[u8], opts: &Options, binary_form: bool) -> PacketValue {
    let packet_sz = match http_line_length(bytes, opts, false) {
        Ok(len) => len,
        Err(verdict) => return verdict,
    };

    // Parse the `packet_sz`-byte line (CRLF included).
    let line = &bytes[..packet_sz];
    let rest = &bytes[packet_sz..];
    let packet = parse_http_request_or_response(bytes, line, binary_form);
    ok_packet(packet, bytes, rest)
}

/// Decode a request-line or status-line slice (delimiter included) into the
/// `{http_request,...}` / `{http_response,...}` / `{http_error,Line}` term.
///
/// OTP source: `packet_parser.c:packet_parse_http` (`*statep == 0` branch).
fn parse_http_request_or_response(source: &[u8], line: &[u8], binary_form: bool) -> PacketValue {
    let body = http_strip_eol(line);
    // OTP uses a case-sensitive "HTTP/" prefix test for the status line. A
    // lowercase "http/" prefix is not a status line and also cannot start a
    // valid request (lowercase "http" is not a known method and `/` is a
    // tspecial separator), so it falls to http_error in both paths.
    if body.len() >= 5 && &body[..5] == b"HTTP/" {
        if let Some(resp) = parse_status_line(source, body, binary_form) {
            return resp;
        }
        return http_error_term(source, line, binary_form);
    }
    parse_request_line(source, body, binary_form)
        .unwrap_or_else(|| http_error_term(source, line, binary_form))
}

/// Status-Line = "HTTP/" major "." minor SP status SP phrase.
/// Returns `{http_response, {Major,Minor}, Status, Phrase}` or `None` on a
/// malformed status line (caller emits `http_error`).
///
/// OTP source: `packet_parse_http` HTTP/ branch (status-line parse).
fn parse_status_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<PacketValue> {
    let mut p = 5; // past "HTTP/"
    let major = scan_digits(body, &mut p)?;
    if p >= body.len() || body[p] != b'.' {
        return None;
    }
    p += 1;
    let minor = scan_digits(body, &mut p)?;
    // At least one SP before the status code.
    if !skip_sp_required(body, &mut p) {
        return None;
    }
    let status = scan_int(body, &mut p);
    // SP* before phrase; OTP requires at least one SP unless nothing remains.
    let before = p;
    skip_sp(body, &mut p);
    if p == before && p < body.len() {
        return None;
    }
    let phrase = &body[p..];
    Some(PacketValue::tuple(vec![
        atom_named("http_response"),
        PacketValue::tuple(vec![
            PacketValue::int(i64::from(major)),
            PacketValue::int(i64::from(minor)),
        ]),
        PacketValue::int(i64::from(status)),
        build_http_string(source, phrase, binary_form),
    ]))
}

/// Request-Line = Method SP Request-URI SP HTTP-Version. OTP is lenient: a
/// two-token line (method + URI, no version) yields version `{0,9}`.
///
/// `body` is the CRLF-stripped line. Returns `None` on a malformed line; the
/// caller then emits `{http_error, Line}` with the original CRLF.
///
/// OTP source: `packet_parse_http` request-line branch.
fn parse_request_line(source: &[u8], body: &[u8], binary_form: bool) -> Option<PacketValue> {
    let mut p = 0;
    // Method: run of non-tspecial bytes.
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let method = &body[..p];
    // Must be non-empty and followed by SP.
    if method.is_empty() || p >= body.len() || !is_sp(body[p]) {
        return None;
    }
    skip_sp(body, &mut p);
    // URI: run of non-SP bytes.
    let uri_start = p;
    while p < body.len() && !is_sp(body[p]) {
        p += 1;
    }
    let uri = &body[uri_start..p];
    if uri.is_empty() {
        return None;
    }
    skip_sp(body, &mut p);

    let method_term = if KNOWN_HTTP_METHODS.iter().any(|&m| m.as_bytes() == method) {
        atom_named(std::str::from_utf8(method).unwrap_or(""))
    } else {
        build_http_string(source, method, binary_form)
    };

    // No version token: HTTP/0.9-style request, version {0,9}.
    if p >= body.len() {
        let uri_term = parse_request_target(source, uri, binary_form);
        return Some(http_request_term(method_term, uri_term, 0, 9));
    }
    // Version: "HTTP/" major "." minor (requires >= 8 remaining bytes).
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
    let uri_term = parse_request_target(source, uri, binary_form);
    Some(http_request_term(method_term, uri_term, major, minor))
}

fn http_request_term(method: PacketValue, uri: PacketValue, major: i32, minor: i32) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("http_request"),
        method,
        uri,
        PacketValue::tuple(vec![
            PacketValue::int(i64::from(major)),
            PacketValue::int(i64::from(minor)),
        ]),
    ])
}

/// Decode the request-target into one of OTP's tagged forms.
///
/// OTP source: `packet_parser.c:http_parse_uri` + `erl_bif_port.c:http_bld_uri`.
///
/// - `*` (exactly one char) -> atom `'*'`.
/// - len <= 1, or first char `/` -> `{abs_path, Str}`.
/// - `http://...` / `https://...` -> `{absoluteURI, Scheme, Host, Port, Path}`.
/// - has a `:` -> `{scheme, Scheme, Rest}`.
/// - otherwise -> bare `Str` (URI_STRING).
fn parse_request_target(source: &[u8], target: &[u8], binary_form: bool) -> PacketValue {
    if target.len() == 1 && target[0] == b'*' {
        return atom_named("*");
    }
    if target.len() <= 1 || target[0] == b'/' {
        return PacketValue::tuple(vec![
            atom_named("abs_path"),
            build_http_string(source, target, binary_form),
        ]);
    }
    if target.len() >= 7 && target[..7].eq_ignore_ascii_case(b"http://") {
        return absolute_uri(source, "http", &target[7..], binary_form);
    }
    if target.len() >= 8 && target[..8].eq_ignore_ascii_case(b"https://") {
        return absolute_uri(source, "https", &target[8..], binary_form);
    }
    match target.iter().position(|&b| b == b':') {
        Some(i) => PacketValue::tuple(vec![
            atom_named("scheme"),
            build_http_string(source, &target[..i], binary_form),
            build_http_string(source, &target[i + 1..], binary_form),
        ]),
        // URI_STRING: bare string, NOT wrapped in abs_path.
        None => build_http_string(source, target, binary_form),
    }
}

/// `{absoluteURI, Scheme, Host, Port|undefined, Path}` for an `http://` /
/// `https://` target. `after` is the portion past the `scheme://`.
///
/// OTP source: `packet_parser.c:http_parse_absoluteURI`.
fn absolute_uri(source: &[u8], scheme: &str, after: &[u8], binary_form: bool) -> PacketValue {
    // host[:port] is everything up to the first `/`; path is the remainder
    // (defaulting to "/").
    let path_start = after.iter().position(|&b| b == b'/').unwrap_or(after.len());
    let authority = &after[..path_start];
    let path: &[u8] = if path_start < after.len() {
        &after[path_start..]
    } else {
        b"/"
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
    // A port is named only when every byte after the colon is a digit and the
    // (C `int`) value is not 0.
    let port_term = port_bytes
        .and_then(|bytes| {
            let mut p = 0;
            let port = scan_int(bytes, &mut p);
            (p == bytes.len() && port != 0).then(|| PacketValue::int(i64::from(port)))
        })
        .unwrap_or_else(|| atom_named("undefined"));
    PacketValue::tuple(vec![
        atom_named("absoluteURI"),
        atom_named(scheme),
        build_http_string(source, host_bytes, binary_form),
        port_term,
        build_http_string(source, path, binary_form),
    ])
}

// ---------------------------------------------------------------------------
// HTTP header parser (Type = :httph_bin / :httph)
// ---------------------------------------------------------------------------

/// Parse one HTTP header line. A header is complete only once a `\n` is found
/// that is *not* followed by a folded continuation line (SP/TAB), so a header
/// whose newline is the last byte of the buffer is `{more, undefined}`. The
/// blank line that ends the headers decodes to `http_eoh` even when it is the
/// whole buffer (see [`http_line_length`]).
///
/// A header name is any run of non-tspecial bytes, the empty one included.
/// Names of at most `HTTP_MAX_NAME_LEN` bytes are title-cased and looked up;
/// longer ones are returned as they came.
///
/// OTP source: `packet_parser.c:TCP_PB_HTTPH` (length, with `*statep = 1`) +
/// `packet_parse_http` (the `*statep != 0` header branch).
fn parse_http_header(bytes: &[u8], opts: &Options, binary_form: bool) -> PacketValue {
    let packet_sz = match http_line_length(bytes, opts, true) {
        Ok(len) => len,
        Err(verdict) => return verdict,
    };

    // Parse exactly the `packet_sz`-byte slice.
    let line = &bytes[..packet_sz];
    let rest = &bytes[packet_sz..];
    let body = http_strip_eol(line);

    // Blank line at head = end of headers.
    if body.is_empty() {
        return ok_packet(atom_named("http_eoh"), bytes, rest);
    }

    // Header name = run of non-tspecial bytes; must be followed by `:`.
    let mut p = 0;
    while p < body.len() && !is_tspecial(body[p]) {
        p += 1;
    }
    let name = &body[..p];
    if p >= body.len() || body[p] != b':' {
        return http_error_ok(bytes, line, rest, binary_form);
    }
    p += 1; // past ':'
    // Skip leading SP/TAB after the colon. Trailing whitespace is preserved
    // (OTP only skips post-colon SP, never trims the value tail).
    skip_sp(body, &mut p);
    let value = &body[p..];

    // {http_header, Bit, Name, Oname, Value}.
    //
    // Known headers -> atom from the canonical table; no transform needed.
    // Unknown headers -> OTP title-cases the Name (3rd) element
    //   (`erl_bif_port.c` `http_header` branch) while Oname (4th) keeps the
    //   raw wire bytes. A name too long for OTP's name buffer is neither
    //   looked up nor title-cased.
    let known = if name.len() <= HTTP_MAX_NAME_LEN {
        lookup_known_header(name)
    } else {
        None
    };
    let (bit_term, name_term) = match known {
        Some((idx, canonical)) => (PacketValue::int(idx as i64), atom_named(canonical)),
        None if name.len() > HTTP_MAX_NAME_LEN => (
            PacketValue::int(0),
            build_http_string(bytes, name, binary_form),
        ),
        None => {
            let title_cased = http_header_title_case(name);
            let name_term = if binary_form {
                PacketValue::Binary(title_cased)
            } else {
                PacketValue::ByteList(title_cased)
            };
            (PacketValue::int(0), name_term)
        }
    };
    let oname_term = build_http_string(bytes, name, binary_form);
    let value_term = build_http_string(bytes, value, binary_form);

    let packet = PacketValue::tuple(vec![
        atom_named("http_header"),
        bit_term,
        name_term,
        oname_term,
        value_term,
    ]);
    ok_packet(packet, bytes, rest)
}

// ---------------------------------------------------------------------------
// HTTP shared helpers
// ---------------------------------------------------------------------------

/// OTP's "backward compatibility" fold: for the HTTP types, when `packet_size`
/// is unset, `line_length` (`trunc_len`) is used as the max packet length.
/// OTP source: `packet_parser.c` HTTP branch (`if (!max_plen) max_plen = trunc_len;`).
fn http_effective_max(opts: &Options) -> Option<usize> {
    opts.packet_size.or(opts.line_length)
}

/// Strip a trailing `\r\n` (or bare `\n`) from a line, matching OTP's
/// `packet_parse_http` preamble.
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

/// `{http_error, Line}` term. The line carries its original CRLF, matching
/// OTP's `http_error_erl(buf, len)` where `len` is the full packet length.
fn http_error_term(source: &[u8], line_with_eol: &[u8], binary_form: bool) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("http_error"),
        build_http_string(source, line_with_eol, binary_form),
    ])
}

/// `{ok, {http_error, Line}, Rest}`.
fn http_error_ok(
    source: &[u8],
    line_with_eol: &[u8],
    rest: &[u8],
    binary_form: bool,
) -> PacketValue {
    ok_packet(
        http_error_term(source, line_with_eol, binary_form),
        source,
        rest,
    )
}

/// OTP's `tspecial` set: control chars (0..=32), DEL/high bytes (>=127), and
/// the explicit separators `()<>@,;:\"/[]?={} \t`. Tokens (methods, header
/// names) are runs of non-tspecial bytes.
///
/// OTP source: `packet_parser.c:http_init` + `is_tspecial` macro.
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

/// Skip at least one SP/TAB; returns false if none were present.
fn skip_sp_required(body: &[u8], p: &mut usize) -> bool {
    let start = *p;
    skip_sp(body, p);
    *p > start
}

/// Scan a run of ASCII digits. Returns `None` if no digit present.
fn scan_digits(body: &[u8], p: &mut usize) -> Option<i32> {
    let start = *p;
    let val = scan_int(body, p);
    if *p == start { None } else { Some(val) }
}

/// Scan a run of ASCII digits, tolerating an empty run (returns 0). OTP
/// accumulates `10*v + digit` in a C `int`, which wraps on the pinned build.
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

// ---------------------------------------------------------------------------
// PacketValue-shape helpers
// ---------------------------------------------------------------------------

/// Read a big-endian unsigned integer from up to 8 header bytes.
fn read_be(bytes: &[u8]) -> usize {
    let mut v: usize = 0;
    for &b in bytes {
        v = (v << 8) | b as usize;
    }
    v
}

fn atom_named(s: &str) -> PacketValue {
    PacketValue::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// `{ok, Packet, RestBin}` -- the success shape.
fn ok_packet(packet: PacketValue, source: &[u8], rest: &[u8]) -> PacketValue {
    PacketValue::tuple(vec![
        atom_named("ok"),
        packet,
        PacketValue::binary_view(source, rest),
    ])
}

/// `{more, undefined}`.
fn more_undefined() -> PacketValue {
    PacketValue::tuple(vec![atom_named("more"), atom_named("undefined")])
}

/// `{more, N}`.
fn more_known(total: usize) -> PacketValue {
    PacketValue::tuple(vec![atom_named("more"), PacketValue::int(total as i64)])
}

/// `{error, Reason}`.
fn error_tuple(reason: PacketValue) -> PacketValue {
    PacketValue::tuple(vec![atom_named("error"), reason])
}

#[cfg(test)]
mod tests {
    //! Each expectation is what `erlang:decode_packet/3` answers on the pinned
    //! OTP for the same arguments.

    use super::*;

    fn opts() -> Options {
        Options {
            packet_size: None,
            line_length: None,
            delimiter: b'\n',
        }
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

    /// The result with every input range read out as the binary it names.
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
        atom_named(name)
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

    /// `{ok, Packet, Rest}`.
    fn ok(packet: PacketValue, rest: &[u8]) -> PacketValue {
        tuple(vec![atom("ok"), packet, bin(rest)])
    }

    /// `{ok, Body, Rest}` for a type that delivers a plain binary.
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
        // `packet_size` does not limit raw packets.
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
        // The verdict comes from the header alone.
        assert_eq!(decode(two, b"\x00\x04", &sized(3)), invalid());
    }

    #[test]
    fn a_total_past_int_max_is_invalid() {
        let four = PacketType::Sized4;
        // 4 + 0x7FFF_FFFB is `INT_MAX`: still a length OTP can wait for.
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

    #[test]
    fn asn1_returns_the_whole_tlv() {
        let asn1 = PacketType::Asn1;
        assert_eq!(decode(asn1, b"\x30", &opts()), more_unknown());
        assert_eq!(decode(asn1, b"\x30\x03ab", &opts()), more(5));
        assert_eq!(
            decode(asn1, b"\x30\x03abcX", &opts()),
            ok_bin(b"\x30\x03abc", b"X")
        );
        // Long length form.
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
        // Long tag form: continuation bytes have the high bit set.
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
        // `packet_size` limits content and padding together.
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
        // A length shorter than the header wraps and trips the guard.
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
        // `<<1:1, Len:15, 1, Major, Minor, ...>>` becomes a handshake message.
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
        // `line_length` splits a long line, with or without its delimiter.
        assert_eq!(decode(line, b"abc", &truncated(3)), ok_bin(b"abc", b""));
        assert_eq!(
            decode(line, b"abcdef\n", &truncated(3)),
            ok_bin(b"abc", b"def\n")
        );
        assert_eq!(decode(line, b"ab", &truncated(3)), more_unknown());
        // `packet_size` counts the delimiter and wins over `line_length`.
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
        // Unknown and lower-case methods are strings; `http` makes them lists.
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
        // No version is HTTP/0.9; characters after the minor version are ignored.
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
        // Version and status accumulate as C `int`s.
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
        // `line_length` stands in for an unset `packet_size`.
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
        // A buffer that is only a line end is one packet with no length check.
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
        // A name may be empty.
        assert_eq!(
            decode(httph_bin, b": foo\r\n\r\n", &opts()),
            ok(header(0, bin(b""), b"", b"foo"), b"\r\n")
        );
        // Folded continuation lines belong to the value.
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
        // A newline at the end of the buffer may still be folded onto.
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
        assert_eq!(PacketType::from_atom("tpkt"), Some(PacketType::Tpkt));
        assert_eq!(PacketType::from_atom("asn2"), None);
        assert_eq!(PacketType::from_int(4), Some(PacketType::Sized4));
        assert_eq!(PacketType::from_int(3), None);
    }
}
