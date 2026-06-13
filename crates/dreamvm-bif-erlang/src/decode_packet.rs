//! `erlang:decode_packet/3` -- HTTP / line / sized packet decoding.
//!
//! OTP exposes a BIF that parses out one "packet" from the head of a binary
//! buffer per protocol grammar. This module reproduces the OTP grammar for
//! all commonly-used packet types.
//!
//! OTP source: `erts/emulator/beam/erl_bif_port.c` (`decode_packet_3`),
//! `erts/emulator/beam/packet_parser.c` (`packet_get_length`,
//! `packet_get_body`), `erts/emulator/beam/packet_parser.h`.
//!
//! ## Return shape
//!
//! `decode_packet(Type, Bin, Opts) -> {ok, Packet, Rest} | {more, Length}
//!  | {error, Reason}`
//!
//! - `Packet`: protocol-specific decoded term (or a plain binary for raw /
//!   sized / line types).
//! - `Rest`: the remaining buffer after the consumed packet.
//! - `{more, N}`: more bytes needed. `N` is the projected total packet length
//!   when known, else the atom `undefined`.
//! - `{error, invalid}`: a malformed packet (OTP uses `invalid` as the reason
//!   for all decode errors).
//!
//! ## Packet types implemented here
//!
//! - `raw` / `0`: return the entire buffer as a single packet in one call.
//!   If the buffer is empty, returns `{more, undefined}`.
//!   OTP source: `packet_parser.c:TCP_PB_RAW`.
//!
//! - `1` / `2` / `4`: length-prefixed packets. The first 1/2/4 bytes encode
//!   the body length as an unsigned big-endian integer; returns
//!   `{ok, BodyBin, RestBin}`. If fewer than `header_len + body_len` bytes are
//!   present, returns `{more, total_len}`.
//!   OTP source: `packet_parser.c:TCP_PB_1/2/4`.
//!
//! - `line`: return one `\n`-terminated line as a packet (newline included).
//!   If no `\n` is present, returns `{more, undefined}`.
//!   OTP source: `packet_parser.c:TCP_PB_LINE_LF`.
//!
//! - `http_bin` / `http`: parse one HTTP/1 request line.
//! - `httph_bin` / `httph`: parse one HTTP/1 header line.
//!   OTP source: `packet_parser.c:TCP_PB_HTTP_BIN / TCP_PB_HTTPH_BIN`.
//!
//! Other OTP packet types (`asn1`, `sunrm`, `cdr`, `fcgi`, `tpkt`, `ssl_tls`)
//! return `{error, invalid}` (OTP badarg) -- they are legitimate badarg
//! territory until a consumer drives them.
//!
//! ## OTP semantics: `http` vs `http_bin`
//!
//! OTP's `packet_callback_args.string_as_bin` selects the string encoding used
//! by `http_bld_string` (`erl_bif_port.c:1278-1290`):
//!
//! - `http_bin` / `httph_bin` (`string_as_bin = 1`): unknown methods and all
//!   URI fields / header values / header onames emitted as **binaries**.
//! - `http` / `httph` (`string_as_bin = 0`): the same slots emitted as
//!   **charlists** (lists of integer codepoints).
//!
//! In both forms, well-known method names (OPTIONS GET HEAD POST PUT DELETE
//! TRACE, from `http_meth_strings[]` in `packet_parser.c:126-133`) are emitted
//! as **atoms**. Well-known header field names (the 52 entries in
//! `http_hdr_strings[]` at `packet_parser.c:64-122`) are also always emitted as
//! atoms; for unknown header names the encoding follows `string_as_bin`.
//!
//! For `:httph` / `:httph_bin`, the second element of the `http_header` tuple
//! is the 1-based index into `http_hdr_strings[]` for known headers, or `0`
//! for unknown ones (`erl_bif_port.c:1385-1390`).
//!
//! - The `packet_size` option caps the accepted packet length; over-limit input
//!   returns `{error, invalid}` (OTP). We honour it the same way.
//! - For sized types (1/2/4), `packet_size` limits the body length, not the
//!   total length including the header prefix.
//!   OTP source: `packet_parser.c` `remain:` label.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

/// `erlang:decode_packet(Type, Bin, Options) -> {ok, Packet, Rest}
///                                            | {more, Length}
///                                            | {error, Reason}`
///
/// Type-dispatch + delegate to one of the per-type parsers below.
///
/// `Type` may be an atom (`raw`, `line`, `http`, `httph`, `http_bin`,
/// `httph_bin`) or an integer (`0`, `1`, `2`, `4`).
///
/// OTP source: `erts/emulator/beam/erl_bif_port.c:decode_packet_3`
#[bif(module = "erlang", name = "decode_packet", arity = 3, cost = 5)]
pub fn bif_decode_packet_3(
    type_term: Term,
    bin_term: Term,
    opts_term: Term,
) -> Result<Term, Exception> {
    // Decode the packet type -- atom or integer.
    let ptype = match type_term.view() {
        ReprView::Atom(a) => {
            PacketType::from_atom(a.atom().as_str()).ok_or_else(Exception::badarg_no_interner)?
        }
        ReprView::Int(i) => PacketType::from_int(i).ok_or_else(Exception::badarg_no_interner)?,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Bin must be a binary.
    let bytes: Vec<u8> = match bin_term.view() {
        ReprView::Binary(b) => b.to_vec(),
        ReprView::Nil => Vec::new(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Parse options (packet_size only; line_delimiter not yet surfaced).
    let packet_size = extract_packet_size(&opts_term)?;

    match ptype {
        PacketType::Raw => parse_raw(&bytes),
        PacketType::Sized1 => parse_sized(&bytes, 1, packet_size),
        PacketType::Sized2 => parse_sized(&bytes, 2, packet_size),
        PacketType::Sized4 => parse_sized(&bytes, 4, packet_size),
        PacketType::Line => parse_line(&bytes, packet_size),
        PacketType::Http | PacketType::HttpBin => {
            parse_http_request_line(&bytes, packet_size, ptype == PacketType::HttpBin)
        }
        PacketType::Httph | PacketType::HttphBin => {
            parse_http_header(&bytes, packet_size, ptype == PacketType::HttphBin)
        }
    }
}

// ---------------------------------------------------------------------------
// PacketType -- closed enum of the supported types
// ---------------------------------------------------------------------------

/// The set of packet types supported by `erlang:decode_packet/3`.
///
/// OTP source: `erl_bif_port.c:decode_packet_3` switch on `BIF_ARG_1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacketType {
    Raw,      // 0 or `raw`
    Sized1,   // 1
    Sized2,   // 2
    Sized4,   // 4
    Line,     // `line`
    Http,     // `http`
    HttpBin,  // `http_bin`
    Httph,    // `httph`
    HttphBin, // `httph_bin`
}

impl PacketType {
    fn from_atom(s: &str) -> Option<Self> {
        match s {
            "raw" => Some(Self::Raw),
            "line" => Some(Self::Line),
            "http" => Some(Self::Http),
            "http_bin" => Some(Self::HttpBin),
            "httph" => Some(Self::Httph),
            "httph_bin" => Some(Self::HttphBin),
            _ => None,
        }
    }

    fn from_int(i: i64) -> Option<Self> {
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
// raw (Type = 0 / `raw`)
// ---------------------------------------------------------------------------

/// Return the entire buffer as one packet.
///
/// OTP: `TCP_PB_RAW` -- if n == 0 return `{more, undefined}`, else return n.
/// The packet body is a plain binary; rest is always `<<>>`.
///
/// OTP source: `erts/emulator/beam/packet_parser.c:packet_get_length`,
/// `TCP_PB_RAW` branch.
fn parse_raw(bytes: &[u8]) -> Result<Term, Exception> {
    if bytes.is_empty() {
        return Ok(more_undefined());
    }
    Ok(ok_packet(Term::binary(bytes.to_vec()), b""))
}

// ---------------------------------------------------------------------------
// Sized (Type = 1 / 2 / 4)
// ---------------------------------------------------------------------------

/// Parse a length-prefixed packet: `[Header(hlen) | Body(plen)]`.
///
/// - Returns `{more, total}` when fewer than `hlen` header bytes are present.
/// - Returns `{more, hlen + plen}` when the full body isn't in the buffer.
/// - Returns `{error, invalid}` when the body exceeds `packet_size`.
/// - Returns `{ok, BodyBin, RestBin}` on success; the header prefix is consumed
///   and the `Packet` term is the body binary with no header.
///
/// OTP source: `erts/emulator/beam/packet_parser.c:packet_get_length`,
/// `TCP_PB_1/2/4` branches + `remain:` label.
/// `erts/emulator/beam/packet_parser.h:packet_get_body` (`*bufp += hlen`).
fn parse_sized(bytes: &[u8], hlen: usize, packet_size: Option<usize>) -> Result<Term, Exception> {
    // Need at least hlen bytes to read the length field.
    if bytes.len() < hlen {
        // {more, undefined} -- we don't yet know the total length.
        return Ok(more_undefined());
    }

    // Decode body length from the big-endian header.
    let plen: usize = match hlen {
        1 => bytes[0] as usize,
        2 => u16::from_be_bytes([bytes[0], bytes[1]]) as usize,
        4 => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize,
        // Framework invariant, not user-reachable: `hlen` is a compile-time
        // literal (1/2/4) at the three `parse_sized` call sites, gated by
        // `PacketType::{Sized1,Sized2,Sized4}` (`from_int` only yields those
        // for inputs 1/2/4). A user `.beam` cannot reach this arm; a hit here
        // is a DREAM dispatch bug.
        _ => unreachable!("hlen must be 1, 2, or 4"),
    };

    // packet_size limits the body length (plen), not the total. OTP source:
    // packet_parser.c `remain:` label: `if (max_plen != 0 && plen > max_plen)`.
    if let Some(max) = packet_size
        && plen > max
    {
        return Ok(error_tuple(atom_named("invalid")));
    }

    let total = hlen + plen;
    if bytes.len() < total {
        // {more, total} -- we know how many bytes we need.
        return Ok(Term::tuple(vec![
            atom_named("more"),
            Term::int(total as i64),
        ]));
    }

    // Full packet available. Packet = body (without header), rest = remainder.
    let body = &bytes[hlen..total];
    let rest = &bytes[total..];
    Ok(ok_packet(Term::binary(body.to_vec()), rest))
}

// ---------------------------------------------------------------------------
// line (Type = `line`)
// ---------------------------------------------------------------------------

/// Return one newline-terminated line (delimiter included) as a packet.
///
/// - Returns `{more, undefined}` if no `\n` is found.
/// - Returns `{error, invalid}` if a line is found but exceeds `packet_size`.
/// - Returns `{ok, LineBin, RestBin}` on success; the newline is included in
///   the packet binary.
///
/// OTP source: `erts/emulator/beam/packet_parser.c:TCP_PB_LINE_LF` branch.
/// This implementation uses the default `\n` delimiter; `line_delimiter` option
/// support may be added when a consumer drives it.
fn parse_line(bytes: &[u8], packet_size: Option<usize>) -> Result<Term, Exception> {
    let Some(nl_pos) = bytes.iter().position(|&b| b == b'\n') else {
        if let Some(max) = packet_size
            && bytes.len() > max
        {
            return Ok(error_tuple(atom_named("invalid")));
        }
        return Ok(more_undefined());
    };

    let len = nl_pos + 1; // newline included, per OTP TCP_PB_LINE_LF.
    if let Some(max) = packet_size
        && len > max
    {
        return Ok(error_tuple(atom_named("invalid")));
    }

    let line = &bytes[..len];
    let rest = &bytes[len..];
    Ok(ok_packet(Term::binary(line.to_vec()), rest))
}

// ---------------------------------------------------------------------------
// Known HTTP methods -- from `http_meth_strings[]` in OTP's packet_parser.c.
// Always emitted as atoms regardless of binary_form.
// OTP source: `erts/emulator/beam/packet_parser.c:126-133`.
// ---------------------------------------------------------------------------

/// Well-known HTTP method names that OTP emits as atoms.
/// Matches `http_meth_strings[]` in `packet_parser.c` exactly.
static KNOWN_HTTP_METHODS: &[&str] = &["OPTIONS", "GET", "HEAD", "POST", "PUT", "DELETE", "TRACE"];

/// Well-known HTTP header field names that OTP emits as atoms.
/// Matches `http_hdr_strings[]` in `packet_parser.c:64-122` exactly.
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

/// Build a string term from raw bytes according to `binary_form`.
///
/// When `binary_form` is true (http_bin / httph_bin): emit as `Repr::Binary`.
/// When `binary_form` is false (http / httph): emit as a charlist (list of
/// integers). OTP's `http_bld_string` does the same switch
/// (`erl_bif_port.c:1278-1290`): `erts_bld_string_n` for charlist,
/// sub-binary / new binary for the binary form.
fn build_http_string(bytes: &[u8], binary_form: bool) -> Term {
    if binary_form {
        Term::binary(bytes.to_vec())
    } else {
        // Charlist: a proper list of integer codepoints.
        bytes_to_charlist(bytes)
    }
}

/// Convert a byte slice to an Erlang charlist (a proper list of small integers).
fn bytes_to_charlist(bytes: &[u8]) -> Term {
    let mut tail = Term::nil();
    for &b in bytes.iter().rev() {
        tail = Term::cons(Term::int(i64::from(b)), tail);
    }
    tail
}

/// Look up a header field name in the canonical `KNOWN_HTTP_HEADERS` table
/// using a case-insensitive ASCII comparison. Returns `Some((1-based index,
/// canonical name))` on a match, `None` otherwise.
///
/// OTP's `packet_parser.c` normalises the header name to Title-Case before
/// hashing, but DREAM uses `eq_ignore_ascii_case` on the raw wire bytes
/// directly -- the result is the same for any input casing. The caller emits
/// `oname` from the raw wire bytes (matching OTP's `oname_ptr` argument), not
/// from the canonical table entry.
fn lookup_known_header(name: &[u8]) -> Option<(usize, &'static str)> {
    KNOWN_HTTP_HEADERS
        .iter()
        .enumerate()
        .find(|&(_, s)| s.as_bytes().eq_ignore_ascii_case(name))
        .map(|(i, &s)| (i + 1, s))
}

/// Emit the header field-name term pair `(bit_term, name_term)` according to
/// OTP's `http_header_erl` logic (`erl_bif_port.c:1380-1412`):
///
/// - Known header: `bit = index + 1` (small integer), `name = atom`.
/// - Unknown header: `bit = 0`, `name = build_http_string(name_bytes)`.
fn header_name_terms(name_bytes: &[u8], binary_form: bool) -> (Term, Term) {
    match lookup_known_header(name_bytes) {
        Some((idx, canonical)) => {
            let bit = Term::int(idx as i64);
            let name = atom_named(canonical);
            (bit, name)
        }
        None => {
            let bit = Term::int(0);
            let name = build_http_string(name_bytes, binary_form);
            (bit, name)
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP request-line parser (Type = :http_bin / :http)
// ---------------------------------------------------------------------------

fn parse_http_request_line(
    bytes: &[u8],
    packet_size: Option<usize>,
    binary_form: bool,
) -> Result<Term, Exception> {
    // Find CRLF that terminates the request line. If absent, return
    // {more, undefined}. (RFC 9112: request-line ends with CRLF.)
    let Some(eol) = find_crlf(bytes) else {
        if let Some(max) = packet_size
            && bytes.len() >= max
        {
            return Ok(error_tuple(atom_named("invalid")));
        }
        return Ok(more_undefined());
    };

    if let Some(max) = packet_size
        && eol > max
    {
        return Ok(error_tuple(atom_named("invalid")));
    }

    let line = &bytes[..eol];
    let rest_start = eol + 2;

    // Parse: METHOD SP request-target SP HTTP/Major.Minor
    let Some((method, after_method)) = split_at_space(line) else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..], binary_form));
    };
    let Some((target, version_str)) = split_at_space(after_method) else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..], binary_form));
    };
    // HTTP/M.N
    let Some(version) = parse_http_version(version_str) else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..], binary_form));
    };

    // Method: atom for known methods, string (binary or charlist) for unknown.
    // OTP source: erl_bif_port.c:1362-1366 (http_request_erl).
    let method_term = if KNOWN_HTTP_METHODS.iter().any(|&m| m.as_bytes() == method) {
        atom_named(std::str::from_utf8(method).unwrap_or(""))
    } else {
        build_http_string(method, binary_form)
    };

    let request_target = parse_request_target(target, method, binary_form);
    let packet = Term::tuple(vec![
        atom_named("http_request"),
        method_term,
        request_target,
        version,
    ]);
    Ok(ok_packet(packet, &bytes[rest_start..]))
}

fn parse_http_version(s: &[u8]) -> Option<Term> {
    // "HTTP/1.1" / "HTTP/1.0"
    if !s.starts_with(b"HTTP/") {
        return None;
    }
    let rest = &s[5..];
    let dot = rest.iter().position(|&b| b == b'.')?;
    let major: u32 = std::str::from_utf8(&rest[..dot]).ok()?.parse().ok()?;
    let minor: u32 = std::str::from_utf8(&rest[dot + 1..]).ok()?.parse().ok()?;
    Some(Term::tuple(vec![
        Term::int(i64::from(major)),
        Term::int(i64::from(minor)),
    ]))
}

/// Decode the request-target into one of OTP's tagged forms. Bandit's
/// `resolve_request_target!` handles `:abs_path` / `:absoluteURI` /
/// `:scheme` / `:*` shapes. The conservative mapping below covers the
/// load-bearing one: an absolute path (`/`, `/foo?bar`, ...) -> `{:abs_path,
/// Str}`. URIs starting with `http://` / `https://` -> `:absoluteURI`. `*`
/// for OPTIONS -> atom `*`. CONNECT's `host:port` -> `:scheme`.
///
/// All string fields follow `binary_form`: binary for `http_bin`, charlist for
/// `http`. OTP source: `erl_bif_port.c:1316-1353` (`http_bld_uri`).
fn parse_request_target(target: &[u8], method: &[u8], binary_form: bool) -> Term {
    if target == b"*" && method == b"OPTIONS" {
        return Term::atom(erly_symbols::Atom::from_utf8(b"*").expect("static atom"));
    }
    if target.starts_with(b"http://") || target.starts_with(b"https://") {
        // {absoluteURI, Scheme, Host, Port|undefined, Path}
        let (scheme, after) = if target.starts_with(b"https://") {
            (b"https".as_slice(), &target[8..])
        } else {
            (b"http".as_slice(), &target[7..])
        };
        // host[:port]/path
        let path_start = after.iter().position(|&b| b == b'/').unwrap_or(after.len());
        let authority = &after[..path_start];
        let path = if path_start < after.len() {
            &after[path_start..]
        } else {
            b"/".as_slice()
        };
        let (host_bytes, port_term) = match authority.iter().position(|&b| b == b':') {
            Some(i) => {
                let host = &authority[..i];
                let port_str = std::str::from_utf8(&authority[i + 1..]).unwrap_or("");
                let port_term: Term = port_str
                    .parse::<u32>()
                    .map(|p| Term::int(i64::from(p)))
                    .unwrap_or_else(|_| {
                        Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static"))
                    });
                (host, port_term)
            }
            None => (
                authority,
                Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static")),
            ),
        };
        return Term::tuple(vec![
            atom_named("absoluteURI"),
            Term::atom(erly_symbols::Atom::from_utf8(scheme).expect("scheme atom")),
            build_http_string(host_bytes, binary_form),
            port_term,
            build_http_string(path, binary_form),
        ]);
    }
    // Default: abs_path
    Term::tuple(vec![
        atom_named("abs_path"),
        build_http_string(target, binary_form),
    ])
}

// ---------------------------------------------------------------------------
// HTTP header parser (Type = :httph_bin / :httph)
// ---------------------------------------------------------------------------

fn parse_http_header(
    bytes: &[u8],
    packet_size: Option<usize>,
    binary_form: bool,
) -> Result<Term, Exception> {
    // Empty-line terminator? `\r\n` at the head of the buffer = end of
    // headers (`:http_eoh`).
    if bytes.starts_with(b"\r\n") {
        return Ok(ok_packet(
            Term::atom(erly_symbols::Atom::from_utf8(b"http_eoh").expect("static")),
            &bytes[2..],
        ));
    }
    let Some(eol) = find_crlf(bytes) else {
        if let Some(max) = packet_size
            && bytes.len() >= max
        {
            return Ok(error_tuple(atom_named("invalid")));
        }
        return Ok(more_undefined());
    };
    if let Some(max) = packet_size
        && eol > max
    {
        return Ok(error_tuple(atom_named("invalid")));
    }

    let line = &bytes[..eol];
    let rest_start = eol + 2;

    // Parse: FIELD ":" OWS VALUE OWS
    let Some(colon) = line.iter().position(|&b| b == b':') else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..], binary_form));
    };
    let field = &line[..colon];
    let value_raw = &line[colon + 1..];
    // Strip leading + trailing optional whitespace (RFC 9110 §5.5: OWS).
    let value = trim_ows(value_raw);

    // {:http_header, Bit, FieldName, Oname, Value}
    //
    // OTP source: erl_bif_port.c:1380-1412 (http_header_erl):
    //   - Known header: bit = index+1 (small int), name = atom.
    //   - Unknown header: bit = 0, name = http_bld_string (charlist or binary).
    //   - oname: always http_bld_string (the original header bytes as received).
    //   - value: always http_bld_string.
    let (bit_term, name_term) = header_name_terms(field, binary_form);
    let oname_term = build_http_string(field, binary_form);
    let value_term = build_http_string(value, binary_form);

    let packet = Term::tuple(vec![
        atom_named("http_header"),
        bit_term,
        name_term,
        oname_term,
        value_term,
    ]);
    Ok(ok_packet(packet, &bytes[rest_start..]))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn extract_packet_size(opts: &Term) -> Result<Option<usize>, Exception> {
    // Walk a proper list of `{packet_size, N}` tuples (plus other keys).
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(None),
            ReprView::Cons(c_h, c_t) => {
                let head = &c_h;
                if let ReprView::Tuple(items) = head.view()
                    && items.len() == 2
                    && let ReprView::Atom(a) = items[0].view()
                    && a.atom().as_str() == "packet_size"
                {
                    let val = match items[1].view() {
                        ReprView::Int(n) if n >= 0 => n as usize,
                        _ => return Err(Exception::badarg_no_interner()),
                    };
                    if val == 0 {
                        return Ok(None);
                    }
                    return Ok(Some(val));
                }
                cur = c_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

fn find_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|w| w == b"\r\n")
}

fn split_at_space(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let sp = line.iter().position(|&b| b == b' ')?;
    Some((&line[..sp], &line[sp + 1..]))
}

fn trim_ows(s: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = s.len();
    while start < end && (s[start] == b' ' || s[start] == b'\t') {
        start += 1;
    }
    while end > start && (s[end - 1] == b' ' || s[end - 1] == b'\t') {
        end -= 1;
    }
    &s[start..end]
}

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// `{ok, Packet, RestBin}` -- the success shape.
fn ok_packet(packet: Term, rest: &[u8]) -> Term {
    Term::tuple(vec![atom_named("ok"), packet, Term::binary(rest.to_vec())])
}

/// `{more, undefined}` -- the "need more data, unknown total" shape.
fn more_undefined() -> Term {
    Term::tuple(vec![
        atom_named("more"),
        Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static")),
    ])
}

/// `{error, Reason}` shape.
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![atom_named("error"), reason])
}

/// `{ok, {:http_error, Line}, Rest}` -- OTP's tagged-malformed shape.
/// The line is encoded as binary or charlist per `binary_form`.
/// OTP source: `erl_bif_port.c:1435-1439` (`http_error_erl`).
fn ok_http_error_tuple(line: &[u8], rest: &[u8], binary_form: bool) -> Term {
    let packet = Term::tuple(vec![
        atom_named("http_error"),
        build_http_string(line, binary_form),
    ]);
    ok_packet(packet, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(s: &[u8]) -> Term {
        Term::binary(s.to_vec())
    }
    fn type_atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static"))
    }

    /// Collect a proper charlist into a byte Vec for assertion.
    fn charlist_to_bytes(t: &Term) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = t;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    match cell_h.view() {
                        ReprView::Int(n) => out.push(n as u8),
                        _ => panic!("charlist element not integer"),
                    }
                    cur = cell_t;
                }
                _ => panic!("not a proper list: {:?}", cur),
            }
        }
        out
    }

    // -----------------------------------------------------------------------
    // http_bin form -- existing behaviour (binaries for strings)
    // -----------------------------------------------------------------------

    #[test]
    fn http_bin_request_line_complete() {
        // decode_packet(http_bin, <<"GET /foo HTTP/1.1\r\nrest">>, [])
        // -> {ok, {http_request, 'GET', {abs_path, <<"/foo">>}, {1,1}}, <<"rest">>}
        // Method 'GET' is known -> atom. abs_path field -> binary.
        // OTP source: erl_bif_port.c:1358-1379 (http_request_erl).
        let result = bif_decode_packet_3_inner(
            type_atom("http_bin"),
            binary(b"GET /foo HTTP/1.1\r\nrest"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                // Packet = {http_request, 'GET', {abs_path, <<"/foo">>}, {1,1}}
                match items[1].view() {
                    ReprView::Tuple(p) => {
                        assert_eq!(p.len(), 4);
                        // Method = atom 'GET'
                        match p[1].view() {
                            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "GET"),
                            _ => panic!("method not atom"),
                        }
                        // Target = {abs_path, <<"/foo">>}
                        match p[2].view() {
                            ReprView::Tuple(uri) => {
                                assert_eq!(uri.len(), 2);
                                match uri[0].view() {
                                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "abs_path"),
                                    _ => panic!("not abs_path"),
                                }
                                match uri[1].view() {
                                    ReprView::Binary(b) => assert_eq!(b, b"/foo"),
                                    _ => panic!("abs_path not binary for http_bin"),
                                }
                            }
                            _ => panic!("target not tuple"),
                        }
                    }
                    _ => panic!("packet not tuple"),
                }
                match items[2].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"rest"),
                    _ => panic!("not binary rest"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_bin_unknown_method_emits_binary() {
        // PATCH is not in OTP's http_meth_strings[] -- emitted as binary for http_bin.
        // OTP: http_request_erl: `meth_term = (meth != NULL) ? meth->atom : http_bld_string`.
        let result = bif_decode_packet_3_inner(
            type_atom("http_bin"),
            binary(b"PATCH /x HTTP/1.1\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => match p[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"PATCH"),
                    _ => panic!("unknown method should be binary for http_bin"),
                },
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_request_line_more() {
        let result = bif_decode_packet_3_inner(
            type_atom("http_bin"),
            binary(b"GET /foo HTTP/1.1"),
            Term::nil(),
        )
        .expect("ok");
        // {more, undefined}
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn httph_bin_known_header_emits_atom_and_index() {
        // decode_packet(httph_bin, <<"Host: example.com\r\nrest">>, [])
        // -> {ok, {http_header, 14, 'Host', <<"Host">>, <<"example.com">>}, <<"rest">>}
        // 'Host' is at 1-based index 14 in KNOWN_HTTP_HEADERS.
        // OTP: bit_term = make_small(name->index + 1), name_term = name->atom.
        let result = bif_decode_packet_3_inner(
            type_atom("httph_bin"),
            binary(b"Host: example.com\r\nrest"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[1].view() {
                    ReprView::Tuple(p) => {
                        assert_eq!(p.len(), 5);
                        match p[0].view() {
                            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "http_header"),
                            _ => panic!("not http_header"),
                        }
                        // bit = 14 (1-based index of "Host")
                        match p[1].view() {
                            ReprView::Int(n) => assert_eq!(n, 14),
                            _ => panic!("bit not integer"),
                        }
                        // name = atom 'Host'
                        match p[2].view() {
                            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "Host"),
                            _ => panic!("field name not atom for known header"),
                        }
                        // oname = <<"Host">> (binary for http_bin)
                        match p[3].view() {
                            ReprView::Binary(b) => assert_eq!(b, b"Host"),
                            _ => panic!("oname not binary for http_bin"),
                        }
                        // value = <<"example.com">>
                        match p[4].view() {
                            ReprView::Binary(b) => assert_eq!(b, b"example.com"),
                            _ => panic!("value not binary"),
                        }
                    }
                    _ => panic!("not packet tuple"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn httph_bin_unknown_header_emits_binary_and_zero_bit() {
        // X-Custom is not in KNOWN_HTTP_HEADERS -> bit=0, name=binary for http_bin.
        let result = bif_decode_packet_3_inner(
            type_atom("httph_bin"),
            binary(b"X-Custom: value\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => {
                    match p[1].view() {
                        ReprView::Int(n) => assert_eq!(n, 0, "bit must be 0 for unknown header"),
                        _ => panic!("bit not integer"),
                    }
                    match p[2].view() {
                        ReprView::Binary(b) => assert_eq!(b, b"X-Custom"),
                        _ => panic!("unknown header name not binary for httph_bin"),
                    }
                }
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_header_eoh() {
        let result =
            bif_decode_packet_3_inner(type_atom("httph_bin"), binary(b"\r\nrest"), Term::nil())
                .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "http_eoh"),
                _ => panic!("not http_eoh"),
            },
            _ => panic!("not tuple"),
        }
    }

    // -----------------------------------------------------------------------
    // http (non-binary) form -- charlists for string fields
    // OTP reference: erl_bif_port.c:1267 (string_as_bin = 0 path).
    // -----------------------------------------------------------------------

    #[test]
    fn http_known_method_emits_atom() {
        // decode_packet(http, <<"GET / HTTP/1.1\r\n">>, [])
        // OTP: known method -> atom regardless of binary_form.
        let result = bif_decode_packet_3_inner(
            type_atom("http"),
            binary(b"GET / HTTP/1.1\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => match p[1].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "GET"),
                    _ => panic!("known method must be atom for http"),
                },
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_abs_path_emits_charlist() {
        // decode_packet(http, <<"GET /foo HTTP/1.1\r\n">>, [])
        // abs_path field -> charlist for http (non-binary) form.
        // OTP source: http_bld_uri -> http_bld_string(string_as_bin=0) -> erts_bld_string_n.
        let result = bif_decode_packet_3_inner(
            type_atom("http"),
            binary(b"GET /foo HTTP/1.1\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => match p[2].view() {
                    ReprView::Tuple(uri) => match uri[1].view() {
                        ReprView::Cons(_, _) | ReprView::Nil => {
                            let bytes = charlist_to_bytes(&uri[1]);
                            assert_eq!(bytes, b"/foo", "abs_path must be charlist for http");
                        }
                        _ => panic!("abs_path not charlist for http form"),
                    },
                    _ => panic!("target not tuple"),
                },
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_unknown_method_emits_charlist() {
        // PATCH is not in http_meth_strings[] -> charlist for http, binary for http_bin.
        let result = bif_decode_packet_3_inner(
            type_atom("http"),
            binary(b"PATCH /x HTTP/1.1\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => match p[1].view() {
                    ReprView::Cons(_, _) | ReprView::Nil => {
                        let bytes = charlist_to_bytes(&p[1]);
                        assert_eq!(bytes, b"PATCH");
                    }
                    _ => panic!("unknown method should be charlist for http"),
                },
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn httph_known_header_emits_atom_value_as_charlist() {
        // decode_packet(httph, <<"Host: example.com\r\n">>, [])
        // Known header -> atom name, charlist value.
        // OTP: bit=14, name='Host', oname=charlist, value=charlist.
        let result = bif_decode_packet_3_inner(
            type_atom("httph"),
            binary(b"Host: example.com\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => {
                    // bit = 14
                    match p[1].view() {
                        ReprView::Int(n) => assert_eq!(n, 14),
                        _ => panic!("bit not integer"),
                    }
                    // name = atom 'Host'
                    match p[2].view() {
                        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "Host"),
                        _ => panic!("known header name not atom for httph"),
                    }
                    // value = charlist "example.com"
                    match p[4].view() {
                        ReprView::Cons(_, _) | ReprView::Nil => {
                            let bytes = charlist_to_bytes(&p[4]);
                            assert_eq!(bytes, b"example.com");
                        }
                        _ => panic!("value not charlist for httph"),
                    }
                }
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn httph_unknown_header_emits_charlist_name_and_zero_bit() {
        // X-Custom is not in KNOWN_HTTP_HEADERS -> bit=0, charlist name for httph.
        let result = bif_decode_packet_3_inner(
            type_atom("httph"),
            binary(b"X-Custom: value\r\n"),
            Term::nil(),
        )
        .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[1].view() {
                ReprView::Tuple(p) => {
                    match p[1].view() {
                        ReprView::Int(n) => assert_eq!(n, 0),
                        _ => panic!("bit not integer"),
                    }
                    match p[2].view() {
                        ReprView::Cons(_, _) | ReprView::Nil => {
                            let bytes = charlist_to_bytes(&p[2]);
                            assert_eq!(bytes, b"X-Custom");
                        }
                        _ => panic!("unknown header name not charlist for httph"),
                    }
                }
                _ => panic!("packet not tuple"),
            },
            _ => panic!("not tuple"),
        }
    }

    // -----------------------------------------------------------------------
    // raw / 0
    // -----------------------------------------------------------------------

    #[test]
    fn raw_returns_whole_buffer() {
        // decode_packet(raw, <<"hello">>, []) -> {ok, <<"hello">>, <<>>}
        // OTP: TCP_PB_RAW -- if n > 0, return all n bytes as one packet.
        let result =
            bif_decode_packet_3_inner(type_atom("raw"), binary(b"hello"), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                match items[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"hello"),
                    _ => panic!("packet not binary"),
                }
                match items[2].view() {
                    ReprView::Binary(b) => assert!(b.is_empty(), "rest must be empty"),
                    _ => panic!("rest not binary"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn raw_integer_zero_alias() {
        // decode_packet(0, <<"hi">>, []) == decode_packet(raw, <<"hi">>, [])
        let result =
            bif_decode_packet_3_inner(Term::int(0), binary(b"hi"), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn raw_empty_buffer_returns_more() {
        // decode_packet(raw, <<>>, []) -> {more, undefined}
        let result =
            bif_decode_packet_3_inner(type_atom("raw"), binary(b""), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    // -----------------------------------------------------------------------
    // sized (1 / 2 / 4)
    // -----------------------------------------------------------------------

    #[test]
    fn sized1_complete_packet() {
        // decode_packet(1, <<3, $a, $b, $c, $x>>, []) -> {ok, <<"abc">>, <<"x">>}
        // OTP: TCP_PB_1 -- 1-byte header encodes body length.
        let buf = [3u8, b'a', b'b', b'c', b'x'];
        let result =
            bif_decode_packet_3_inner(Term::int(1), binary(&buf), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                match items[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"abc"),
                    _ => panic!("body not binary"),
                }
                match items[2].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"x"),
                    _ => panic!("rest not binary"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn sized1_more_when_header_missing() {
        // decode_packet(1, <<>>, []) -> {more, undefined}
        let result = bif_decode_packet_3_inner(Term::int(1), binary(b""), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
                // undefined when we can't even read the header
                match items[1].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "undefined"),
                    _ => panic!("expected undefined"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn sized1_more_when_body_incomplete() {
        // decode_packet(1, <<5, $a, $b>>, []) -> {more, 6}  (need 1+5=6 total)
        let buf = [5u8, b'a', b'b'];
        let result =
            bif_decode_packet_3_inner(Term::int(1), binary(&buf), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
                match items[1].view() {
                    ReprView::Int(n) => assert_eq!(n, 6),
                    _ => panic!("expected integer total"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn sized2_complete_packet() {
        // decode_packet(2, <<0, 3, $a, $b, $c>>, []) -> {ok, <<"abc">>, <<>>}
        let buf = [0u8, 3u8, b'a', b'b', b'c'];
        let result =
            bif_decode_packet_3_inner(Term::int(2), binary(&buf), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"abc"),
                    _ => panic!("body not binary"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn sized4_complete_packet() {
        // decode_packet(4, <<0,0,0,3,$a,$b,$c,$d>>, []) -> {ok, <<"abc">>, <<"d">>}
        let buf = [0u8, 0, 0, 3, b'a', b'b', b'c', b'd'];
        let result =
            bif_decode_packet_3_inner(Term::int(4), binary(&buf), Term::nil()).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                match items[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"abc"),
                    _ => panic!("body not binary"),
                }
                match items[2].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"d"),
                    _ => panic!("rest not binary"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn sized1_packet_size_exceeded_returns_error() {
        // decode_packet(1, <<10, "0123456789">>, [{packet_size, 5}])
        // -> {error, invalid} because body len 10 > packet_size 5.
        // OTP source: packet_parser.c `remain:` label.
        let mut buf = vec![10u8];
        buf.extend_from_slice(b"0123456789");
        let opts = Term::cons(
            Term::tuple(vec![type_atom("packet_size"), Term::int(5)]),
            Term::nil(),
        );
        let result = bif_decode_packet_3_inner(Term::int(1), binary(&buf), opts).expect("ok");
        match result.view() {
            ReprView::Tuple(items) => match items[0].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "error"),
                _ => panic!("not error"),
            },
            _ => panic!("not tuple"),
        }
    }

    // -----------------------------------------------------------------------
    // line
    // -----------------------------------------------------------------------

    #[test]
    fn line_complete() {
        // decode_packet(line, <<"hello\nworld">>, []) -> {ok, <<"hello\n">>, <<"world">>}
        // OTP: TCP_PB_LINE_LF -- newline included in packet.
        let result =
            bif_decode_packet_3_inner(type_atom("line"), binary(b"hello\nworld"), Term::nil())
                .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                match items[1].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"hello\n"),
                    _ => panic!("packet not binary"),
                }
                match items[2].view() {
                    ReprView::Binary(b) => assert_eq!(b, b"world"),
                    _ => panic!("rest not binary"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn line_no_newline_returns_more() {
        // decode_packet(line, <<"hello">>, []) -> {more, undefined}
        let result = bif_decode_packet_3_inner(type_atom("line"), binary(b"hello"), Term::nil())
            .expect("ok");
        match result.view() {
            ReprView::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match items[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
            }
            _ => panic!("not tuple"),
        }
    }
}
