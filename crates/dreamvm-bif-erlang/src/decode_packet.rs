//! `erlang:decode_packet/3` -- HTTP / line packet decoding.
//!
//! OTP exposes a NIF that parses out one "packet" from the head of a
//! binary buffer per protocol grammar; DREAM cannot autoload a NIF, so
//! this BIF reproduces the OTP grammar for the packet types Phase 6.3
//! actually drives. Bandit's HTTP/1.1 read loop uses `:http_bin` for the
//! request line and `:httph_bin` for each header.
//!
//! OTP source: `erts/emulator/beam/erl_bif_decode_packet.c`,
//! `lib/stdlib/src/erl_packet.erl` (the user-facing wrapper is the BIF
//! itself; no Erlang body).
//!
//! ## Return shape
//!
//! `decode_packet(Type, Bin, Opts) -> {ok, Packet, Rest} | {more, Length}
//!  | {error, Reason}`
//!
//! - `Packet`: protocol-specific decoded term.
//! - `Rest`: the remaining buffer after the consumed packet.
//! - `{more, N}`: more bytes needed before the packet completes. `N` is
//!   the projected total packet length when known, else the atom
//!   `undefined` (represented as `Atom("undefined")`).
//! - `{error, _}`: a malformed packet.
//!
//! ## Packet types implemented here
//!
//! - `:http_bin`: parse one HTTP/1 request line. Returns
//!   `{:http_request, Method, RequestTarget, {Major, Minor}}`. `Method`
//!   is a binary; well-known atoms aren't synthesised here (Bandit
//!   passes the result through `to_string/1` anyway).
//! - `:httph_bin`: parse one HTTP/1 header. Returns
//!   `{:http_header, 0, Field, undefined, Value}` for an ordinary
//!   header, or `:http_eoh` at the empty line terminator.
//!
//! Other OTP packet types (`http`, `httph`, `line`, `asn1`, `cdr`, ...)
//! return `{error, packet_type_not_supported}` for now; add them as
//! Phase 6.3 surfaces a consumer.
//!
//! ## OTP semantics nuance
//!
//! - `:http_bin` and `:httph_bin` return the field/method as **binaries**
//!   (the `_bin` suffix); the non-_bin variants would return atoms /
//!   strings. Bandit uses the binary form.
//! - For `:httph_bin`, the OTP NIF recognises a set of well-known header
//!   names as atoms in the `HeaderField` slot (e.g. `'Content-Length'`,
//!   `'Host'`). DREAM returns binaries unconditionally; Bandit calls
//!   `to_string/1` so the difference is invisible to the application.
//! - The `packet_size` option caps the projected size; over-limit input
//!   returns `{error, invalid}` (OTP). We honour it the same way.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Cost charged per `decode_packet/3` call. The packet parse is O(N) in
/// the buffer; charge a modest fixed cost since the buffers Bandit
/// passes are bounded by `max_request_line_length` / `max_header_length`
/// (10 KiB defaults).
pub const DECODE_PACKET_COST: u32 = 5;

/// `erlang:decode_packet(Type, Bin, Options) -> {ok, Packet, Rest}
///                                            | {more, Length}
///                                            | {error, Reason}`
///
/// Type-dispatch + delegate to one of the per-type parsers below.
#[bif(module = "erlang", name = "decode_packet", arity = 3, cost = 5)]
pub fn bif_decode_packet_3(
    type_term: Term,
    bin_term: Term,
    opts_term: Term,
) -> Result<Term, Exception> {
    // Type must be an atom.
    let type_atom = match &type_term.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Bin must be a binary.
    let bytes: Vec<u8> = match &bin_term.0 {
        Repr::Binary(b) => b.clone(),
        Repr::Nil => Vec::new(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Parse the `packet_size` option, if present.
    let packet_size = extract_packet_size(&opts_term)?;

    match type_atom.as_str() {
        "http_bin" | "http" => {
            parse_http_request_line(&bytes, packet_size, type_atom == "http_bin")
        }
        "httph_bin" | "httph" => parse_http_header(&bytes, packet_size, type_atom == "httph_bin"),
        // Atoms like `raw` / `0` / `line` are not driven by the v0.5
        // workload yet; surface a clear error if a consumer surfaces them.
        _ => Ok(error_tuple(atom_named("packet_type_not_supported"))),
    }
}

// ---------------------------------------------------------------------------
// HTTP request-line parser (Type = :http_bin / :http)
// ---------------------------------------------------------------------------

fn parse_http_request_line(
    bytes: &[u8],
    packet_size: Option<usize>,
    _binary_form: bool,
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
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..]));
    };
    let Some((target, version_str)) = split_at_space(after_method) else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..]));
    };
    // HTTP/M.N
    let Some(version) = parse_http_version(version_str) else {
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..]));
    };

    let request_target = parse_request_target(target, method);
    let packet = Term(Repr::Tuple(vec![
        atom_named("http_request"),
        Term(Repr::Binary(method.to_vec())),
        request_target,
        version,
    ]));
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
    Some(Term(Repr::Tuple(vec![
        Term::int(i64::from(major)),
        Term::int(i64::from(minor)),
    ])))
}

/// Decode the request-target into one of OTP's tagged forms. Bandit's
/// `resolve_request_target!` handles `:abs_path` / `:absoluteURI` /
/// `:scheme` / `:*` shapes. The conservative mapping below covers the
/// load-bearing one: an absolute path (`/`, `/foo?bar`, ...) → `{:abs_path,
/// Bin}`. URIs starting with `http://` / `https://` → `:absoluteURI`. `*`
/// for OPTIONS → atom `*`. CONNECT's `host:port` → `:scheme`.
fn parse_request_target(target: &[u8], method: &[u8]) -> Term {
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
        return Term(Repr::Tuple(vec![
            atom_named("absoluteURI"),
            Term::atom(erly_symbols::Atom::from_utf8(scheme).expect("scheme atom")),
            Term(Repr::Binary(host_bytes.to_vec())),
            port_term,
            Term(Repr::Binary(path.to_vec())),
        ]));
    }
    // Default: abs_path
    Term(Repr::Tuple(vec![
        atom_named("abs_path"),
        Term(Repr::Binary(target.to_vec())),
    ]))
}

// ---------------------------------------------------------------------------
// HTTP header parser (Type = :httph_bin / :httph)
// ---------------------------------------------------------------------------

fn parse_http_header(
    bytes: &[u8],
    packet_size: Option<usize>,
    _binary_form: bool,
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
        return Ok(ok_http_error_tuple(line, &bytes[rest_start..]));
    };
    let field = &line[..colon];
    let value_raw = &line[colon + 1..];
    // Strip leading + trailing optional whitespace (RFC 9110 §5.5: OWS).
    let value = trim_ows(value_raw);

    // {:http_header, 0, FieldBin, undefined, ValueBin}
    let packet = Term(Repr::Tuple(vec![
        atom_named("http_header"),
        Term::int(0),
        Term(Repr::Binary(field.to_vec())),
        Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static")),
        Term(Repr::Binary(value.to_vec())),
    ]));
    Ok(ok_packet(packet, &bytes[rest_start..]))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn extract_packet_size(opts: &Term) -> Result<Option<usize>, Exception> {
    // Walk a proper list of `{packet_size, N}` tuples (plus other keys).
    let mut cur = opts;
    loop {
        match &cur.0 {
            Repr::Nil => return Ok(None),
            Repr::Cons(c) => {
                let head = &c.0;
                if let Repr::Tuple(items) = &head.0
                    && items.len() == 2
                    && let Repr::Atom(a) = &items[0].0
                    && a.atom().as_str() == "packet_size"
                {
                    let val = match &items[1].0 {
                        Repr::Int(n) if *n >= 0 => *n as usize,
                        _ => return Err(Exception::badarg_no_interner()),
                    };
                    if val == 0 {
                        return Ok(None);
                    }
                    return Ok(Some(val));
                }
                cur = &c.1;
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
    Term(Repr::Tuple(vec![
        atom_named("ok"),
        packet,
        Term(Repr::Binary(rest.to_vec())),
    ]))
}

/// `{more, undefined}` -- the "need more data, unknown total" shape.
fn more_undefined() -> Term {
    Term(Repr::Tuple(vec![
        atom_named("more"),
        Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static")),
    ]))
}

/// `{error, Reason}` shape.
fn error_tuple(reason: Term) -> Term {
    Term(Repr::Tuple(vec![atom_named("error"), reason]))
}

/// `{ok, {:http_error, BinLine}, Rest}` -- OTP's tagged-malformed shape.
fn ok_http_error_tuple(line: &[u8], rest: &[u8]) -> Term {
    let packet = Term(Repr::Tuple(vec![
        atom_named("http_error"),
        Term(Repr::Binary(line.to_vec())),
    ]));
    ok_packet(packet, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(s: &[u8]) -> Term {
        Term(Repr::Binary(s.to_vec()))
    }
    fn type_atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static"))
    }

    #[test]
    fn http_request_line_complete() {
        let result = bif_decode_packet_3_inner(
            type_atom("http_bin"),
            binary(b"GET /foo HTTP/1.1\r\nrest"),
            Term(Repr::Nil),
        )
        .expect("ok");
        // Should be {ok, {http_request, <<"GET">>, {abs_path, <<"/foo">>}, {1,1}}, <<"rest">>}
        match &result.0 {
            Repr::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match &items[0].0 {
                    Repr::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                    _ => panic!("not ok"),
                }
                match &items[2].0 {
                    Repr::Binary(b) => assert_eq!(b.as_slice(), b"rest"),
                    _ => panic!("not binary rest"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_request_line_more() {
        let result = bif_decode_packet_3_inner(
            type_atom("http_bin"),
            binary(b"GET /foo HTTP/1.1"),
            Term(Repr::Nil),
        )
        .expect("ok");
        // {more, undefined}
        match &result.0 {
            Repr::Tuple(items) => {
                assert_eq!(items.len(), 2);
                match &items[0].0 {
                    Repr::Atom(a) => assert_eq!(a.atom().as_str(), "more"),
                    _ => panic!("not more"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_header_complete() {
        let result = bif_decode_packet_3_inner(
            type_atom("httph_bin"),
            binary(b"Host: example.com\r\nrest"),
            Term(Repr::Nil),
        )
        .expect("ok");
        match &result.0 {
            Repr::Tuple(items) => {
                assert_eq!(items.len(), 3);
                match &items[1].0 {
                    Repr::Tuple(p) => {
                        assert_eq!(p.len(), 5);
                        match &p[0].0 {
                            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "http_header"),
                            _ => panic!("not http_header"),
                        }
                        match &p[2].0 {
                            Repr::Binary(b) => assert_eq!(b.as_slice(), b"Host"),
                            _ => panic!("field"),
                        }
                        match &p[4].0 {
                            Repr::Binary(b) => assert_eq!(b.as_slice(), b"example.com"),
                            _ => panic!("value"),
                        }
                    }
                    _ => panic!("not packet tuple"),
                }
            }
            _ => panic!("not tuple"),
        }
    }

    #[test]
    fn http_header_eoh() {
        let result =
            bif_decode_packet_3_inner(type_atom("httph_bin"), binary(b"\r\nrest"), Term(Repr::Nil))
                .expect("ok");
        match &result.0 {
            Repr::Tuple(items) => match &items[1].0 {
                Repr::Atom(a) => assert_eq!(a.atom().as_str(), "http_eoh"),
                _ => panic!("not http_eoh"),
            },
            _ => panic!("not tuple"),
        }
    }
}
