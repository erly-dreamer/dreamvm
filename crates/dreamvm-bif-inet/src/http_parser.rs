//! HTTP line parser for the `{packet, http}` / `{packet, http_bin}` inet modes.
//!
//! On the passive `recv` path, a socket in `http`/`http_bin` mode parses ONE
//! HTTP line per `recv` and returns a parsed structure instead of raw bytes.
//! The parser is a faithful port of OTP's `packet_parse_http`
//! (`erts/emulator/beam/packet_parser.c`) plus the known-method and
//! known-header atom tables and the URI sub-parser. The Erlang-tuple shapes
//! are produced from these structures in `tcp.rs`, matching the
//! `http_request_inetdrv` / `http_response_inetdrv` / `http_header_inetdrv` /
//! `http_eoh_inetdrv` / `http_error_inetdrv` builders in
//! `erts/emulator/drivers/common/inet_drv.c`.
//!
//! `http` vs `http_bin` differ only in how strings are rendered: `http`
//! produces charlists, `http_bin` produces binaries (`http_load_string`,
//! `inet_drv.c:2798`). The parser is mode-agnostic and hands back raw byte
//! slices; the binary-vs-charlist choice lives at the term-build boundary.
//!
//! ## State machine
//!
//! OTP keeps a per-descriptor `statep`: `0` means the next line is a
//! start-line (request-line or status-line), `!0` means the next line is a
//! header. End-of-headers (`http_eoh`) resets `statep` to `0` so the next
//! `recv` parses a fresh start-line -- there is NO implicit switch to raw
//! after `http_eoh`. A consumer that wants the body reads it by switching the
//! socket to `{packet, raw}` itself (this is exactly what `httpd` / `cowboy`
//! do). Verified against OTP 29.0.1: after `http_eoh`, a body with no CRLF
//! blocks the next `recv` (it is treated as a partial start-line), and an
//! explicit-length `recv` returns `{error, einval}`.

/// Known HTTP header field names, in OTP's exact table order. The 1-based
/// position in this table (`index + 1`) is the bit14 `FieldNum` returned in
/// `{http_header, FieldNum, Field, Reserved, Value}`.
///
/// Ported verbatim from `http_hdr_strings[]` in
/// `erts/emulator/beam/packet_parser.c:68`. Order is load-bearing: it fixes
/// the `FieldNum` each known header reports.
pub(crate) const HTTP_HDR_STRINGS: &[&str] = &[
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

/// Known HTTP methods, ported verbatim from `http_meth_strings[]` in
/// `erts/emulator/beam/packet_parser.c:125`. A method matched here is rendered
/// as an atom (e.g. `'GET'`); an unmatched method is rendered as a string.
pub(crate) const HTTP_METH_STRINGS: &[&str] =
    &["OPTIONS", "GET", "HEAD", "POST", "PUT", "DELETE", "TRACE"];

/// Maximum header-name length OTP normalises in place (`HTTP_MAX_NAME_LEN`,
/// `packet_parser.c:63`). A name longer than this is not case-normalised and
/// is never matched against the known-header table (returned as the original
/// bytes with `FieldNum = 0`).
const HTTP_MAX_NAME_LEN: usize = 50;

/// Look up a header field name (case-insensitively, OTP-canonicalised) in the
/// known-header table, returning its 1-based `FieldNum` and the canonical atom
/// name. OTP's hash is just an accelerator over a case-canonical compare; the
/// canonicalisation is "first letter and each letter after `-` uppercase, all
/// others lowercase" (`packet_parser.c:817`). We canonicalise both sides and
/// compare, which is observationally identical.
fn lookup_header(canonical: &str) -> Option<(usize, &'static str)> {
    HTTP_HDR_STRINGS
        .iter()
        .position(|h| h.eq_ignore_ascii_case(canonical))
        .map(|i| (i + 1, HTTP_HDR_STRINGS[i]))
}

/// Look up a method name in the known-method table. Methods are matched
/// case-sensitively in OTP (the hash is fed the raw bytes, no folding).
fn lookup_method(meth: &[u8]) -> Option<&'static str> {
    HTTP_METH_STRINGS
        .iter()
        .find(|m| m.as_bytes() == meth)
        .copied()
}

/// `tspecial` test -- the HTTP token-separator set. A method or header name
/// runs until the first tspecial. Ported from OTP's `tspecial[]` init in
/// `init_tspecial` (`packet_parser.c`): SP, HT, and the RFC2616 separators
/// `()<>@,;:\\"/[]?={}`.
fn is_tspecial(c: u8) -> bool {
    matches!(
        c,
        b' ' | b'\t'
            | b'('
            | b')'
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
    )
}

/// A parsed HTTP version `{Major, Minor}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HttpVersion {
    pub(crate) major: u32,
    pub(crate) minor: u32,
}

/// A parsed request-URI, mirroring OTP's `PacketHttpURI` cases and the tuple
/// shapes built by `http_load_uri` (`inet_drv.c:2856`). String fields hold raw
/// byte slices so the term-build site can render them as charlist or binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HttpUri {
    /// `'*'` -- the asterisk-form request target.
    Star,
    /// `{abs_path, Path}`.
    AbsPath(Vec<u8>),
    /// `{absoluteURI, Scheme, Host, Port, Path}` where `Scheme` is `http` or
    /// `https` and `Port` is `Some(n)` or `None` (=> `undefined`).
    AbsoluteUri {
        https: bool,
        host: Vec<u8>,
        port: Option<u32>,
        path: Vec<u8>,
    },
    /// `{scheme, Scheme, String}` -- a `scheme:rest` target that is not http(s).
    Scheme { scheme: Vec<u8>, rest: Vec<u8> },
    /// A bare string target (no scheme, no leading `/`).
    String(Vec<u8>),
}

/// The result of parsing one HTTP line, structurally matching OTP's five
/// packet callbacks. String fields are raw bytes; the term-build site chooses
/// charlist vs binary by mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HttpParsed {
    /// `{http_request, Method, Uri, Version}`. `method` is `Ok(atom_name)` for a
    /// known method, `Err(bytes)` for an unknown one.
    Request {
        method: Result<&'static str, Vec<u8>>,
        uri: HttpUri,
        version: HttpVersion,
    },
    /// `{http_response, Version, Status, Phrase}`.
    Response {
        version: HttpVersion,
        status: u32,
        phrase: Vec<u8>,
    },
    /// `{http_header, FieldNum, Field, Reserved, Value}`. `field` is
    /// `Ok((field_num, atom_name))` for a known header, `Err(name_bytes)` for
    /// an unknown one (with `FieldNum = 0`). `reserved` is the ORIGINAL-case
    /// header name as received. `value` is the trimmed-leading value bytes.
    Header {
        field: Result<(usize, &'static str), Vec<u8>>,
        reserved: Vec<u8>,
        value: Vec<u8>,
    },
    /// `http_eoh` -- the blank line ending the header block.
    Eoh,
    /// `{http_error, Line}` -- a malformed line. `line` is the ORIGINAL line
    /// bytes including any trailing CRLF, exactly as OTP returns them.
    Error(Vec<u8>),
}

/// HTTP parse state. `StartLine` expects a request-line or status-line;
/// `Header` expects a header line or the blank end-of-headers line. Mirrors
/// OTP's `statep` (0 / !0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpState {
    StartLine,
    Header,
}

/// Parse one complete HTTP line (delimiter included) given the current state.
///
/// Returns the parsed structure and the NEXT state. A malformed line yields
/// `HttpParsed::Error` carrying the original line bytes and leaves the state
/// unchanged (OTP does not advance `statep` on `-1`). `http_eoh` transitions
/// back to `StartLine`.
///
/// `line` is the raw line *including* its terminating `\n` (and optional
/// preceding `\r`); the trailing CRLF (or lone NL) is stripped internally
/// before parsing, matching OTP `packet_parse_http`'s
/// "remove trailing CRNL" step (`packet_parser.c:670`).
pub(crate) fn parse_line(line: &[u8], state: HttpState) -> (HttpParsed, HttpState) {
    let n = strip_crlf(line);
    let body = &line[..n];

    match state {
        HttpState::StartLine => match parse_start_line(body) {
            Some(parsed) => (parsed, HttpState::Header),
            // OTP returns the ORIGINAL line bytes (with CRLF) on error.
            None => (HttpParsed::Error(line.to_vec()), HttpState::StartLine),
        },
        HttpState::Header => {
            if body.is_empty() {
                // Blank line: end of headers. Reset to start-line for the next
                // request (OTP `*statep = 0`).
                (HttpParsed::Eoh, HttpState::StartLine)
            } else {
                match parse_header(body) {
                    Some(parsed) => (parsed, HttpState::Header),
                    None => (HttpParsed::Error(line.to_vec()), HttpState::Header),
                }
            }
        }
    }
}

/// Strip a trailing `\r\n` (preferred) or a lone `\n` and return the resulting
/// length. Mirrors `packet_parser.c:670`.
fn strip_crlf(line: &[u8]) -> usize {
    let n = line.len();
    if n >= 2 && line[n - 2] == b'\r' {
        n - 2
    } else if n >= 1 && line[n - 1] == b'\n' {
        n - 1
    } else {
        n
    }
}

/// Parse a start-line: a status-line (`HTTP/x.y ...`) or a request-line.
/// `buf` has had its trailing CRLF stripped. `None` => malformed.
fn parse_start_line(buf: &[u8]) -> Option<HttpParsed> {
    if buf.len() >= 5 && &buf[..5] == b"HTTP/" {
        parse_status_line(buf)
    } else {
        parse_request_line(buf)
    }
}

/// Parse `HTTP-Version SP Status-Code SP Reason-Phrase`. The reason phrase may
/// be empty (`packet_parser.c:721`).
fn parse_status_line(buf: &[u8]) -> Option<HttpParsed> {
    let mut p = &buf[5..]; // skip "HTTP/"

    let (major, rest) = take_uint(p)?;
    // OTP requires a '.' immediately after the major digits.
    if rest.first() != Some(&b'.') {
        return None;
    }
    p = &rest[1..];
    let (minor, rest) = take_uint(p)?;
    p = rest;
    // Require at least one SP after the version.
    let rest = take_sp_required(p)?;
    p = rest;

    let (status, rest) = take_uint(p)?;
    p = rest;
    // SP run after the status code: required only if there is a reason phrase
    // (`if (ptr==p0 && n>0) return -1;`).
    let before = p.len();
    let rest = skip_sp(p);
    if rest.len() == before && !rest.is_empty() {
        return None;
    }
    p = rest;

    Some(HttpParsed::Response {
        version: HttpVersion { major, minor },
        status,
        phrase: p.to_vec(),
    })
}

/// Parse `Method SP Request-URI SP HTTP-Version`. Supports the HTTP/0.9 form
/// (`Method SP Request-URI` with no version => `{0, 9}`).
fn parse_request_line(buf: &[u8]) -> Option<HttpParsed> {
    let mut p = buf;

    // Method: runs until the first tspecial, then must be followed by SP.
    let meth_end = p.iter().position(|&c| is_tspecial(c)).unwrap_or(p.len());
    if meth_end == 0 || meth_end == p.len() || p[meth_end] != b' ' {
        return None;
    }
    let meth_bytes = &p[..meth_end];
    let method = match lookup_method(meth_bytes) {
        Some(name) => Ok(name),
        None => Err(meth_bytes.to_vec()),
    };
    p = &p[meth_end..];

    // Skip SP run between method and URI.
    p = skip_sp(p);

    // URI: runs until the next SP.
    let uri_end = p.iter().position(|&c| c == b' ').unwrap_or(p.len());
    if uri_end == 0 {
        return None;
    }
    let uri_bytes = &p[..uri_end];
    p = &p[uri_end..];

    // Skip SP run between URI and version.
    p = skip_sp(p);

    if p.is_empty() {
        // HTTP/0.9 simple request: no version => {0, 9}.
        return Some(HttpParsed::Request {
            method,
            uri: parse_uri(uri_bytes),
            version: HttpVersion { major: 0, minor: 9 },
        });
    }

    // "HTTP/" major "." minor
    if p.len() < 8 || &p[..5] != b"HTTP/" {
        return None;
    }
    p = &p[5..];
    let (major, rest) = take_uint(p)?;
    p = rest;
    // Must be exactly a '.' here.
    if p.first() != Some(&b'.') {
        return None;
    }
    p = &p[1..];
    let (minor, rest) = take_uint(p)?;
    let _ = rest;

    Some(HttpParsed::Request {
        method,
        uri: parse_uri(uri_bytes),
        version: HttpVersion { major, minor },
    })
}

/// Parse a header line. `buf` is non-empty and CRLF-stripped. `None` =>
/// malformed (no `:` after the name).
fn parse_header(buf: &[u8]) -> Option<HttpParsed> {
    // Walk the name, OTP-canonicalising (first char + each char after '-'
    // uppercase, others lowercase) up to HTTP_MAX_NAME_LEN. OTP stops the walk
    // at the first tspecial; the name must then be terminated by ':'.
    let mut canonical = String::new();
    let mut up = true;
    let mut name_len = 0usize;
    let mut idx = 0usize;
    while idx < buf.len() && !is_tspecial(buf[idx]) {
        let c = buf[idx];
        if name_len < HTTP_MAX_NAME_LEN {
            let cc = if up {
                up = false;
                c.to_ascii_uppercase()
            } else if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else if c == b'-' {
                up = true;
                c
            } else {
                c
            };
            canonical.push(cc as char);
        }
        name_len += 1;
        idx += 1;
    }
    // The separator after the name must be ':'. (OTP: `if (*ptr != ':')` after
    // exiting the name loop; running off the end is also `-1` because the loop
    // body returns -1 when `--n == 0`.)
    if idx >= buf.len() || buf[idx] != b':' {
        return None;
    }
    let oname = &buf[..idx]; // ORIGINAL-case name (the Reserved field).

    // A name longer than HTTP_MAX_NAME_LEN is never matched and is returned as
    // the original bytes (FieldNum 0), per OTP's `name_ptr = buf` branch.
    let field = if name_len <= HTTP_MAX_NAME_LEN {
        match lookup_header(&canonical) {
            Some((num, atom)) => Ok((num, atom)),
            None => Err(canonical.into_bytes()),
        }
    } else {
        Err(oname.to_vec())
    };

    // Skip the ':' and the SP run after it.
    let mut value = &buf[idx + 1..];
    value = skip_sp(value);

    Some(HttpParsed::Header {
        field,
        reserved: oname.to_vec(),
        value: value.to_vec(),
    })
}

/// Parse a request-URI into its OTP cases. Ported from `http_parse_uri`
/// (`packet_parser.c:615`).
fn parse_uri(uri: &[u8]) -> HttpUri {
    if uri.len() == 1 && uri[0] == b'*' {
        HttpUri::Star
    } else if uri.len() <= 1 || uri[0] == b'/' {
        HttpUri::AbsPath(uri.to_vec())
    } else if uri.len() >= 7 && uri[..7].eq_ignore_ascii_case(b"http://") {
        parse_absolute_uri(&uri[7..], false)
    } else if uri.len() >= 8 && uri[..8].eq_ignore_ascii_case(b"https://") {
        parse_absolute_uri(&uri[8..], true)
    } else if let Some(colon) = uri.iter().position(|&c| c == b':') {
        HttpUri::Scheme {
            scheme: uri[..colon].to_vec(),
            rest: uri[colon + 1..].to_vec(),
        }
    } else {
        HttpUri::String(uri.to_vec())
    }
}

/// Parse the host[:port]path portion of an absolute URI. Ported from
/// `http_parse_absoluteURI` (`packet_parser.c:521`), including the IPv6
/// bracket form and the "no path => `/`" default.
fn parse_absolute_uri(rest: &[u8], https: bool) -> HttpUri {
    // Split off the path at the first '/'. No '/' => path defaults to "/".
    let (hostport, path): (&[u8], Vec<u8>) = match rest.iter().position(|&c| c == b'/') {
        None => (rest, b"/".to_vec()),
        Some(slash) => (&rest[..slash], rest[slash..].to_vec()),
    };

    let (host, port) = split_host_port(hostport);
    HttpUri::AbsoluteUri {
        https,
        host: host.to_vec(),
        port,
        path,
    }
}

/// Split `host[:port]` into the host slice and an optional port. Handles the
/// IPv6 `[..]:port` bracket form. Mirrors the port-parse logic in
/// `http_parse_absoluteURI`: a non-numeric or zero port yields `None`
/// (=> `undefined`).
fn split_host_port(hp: &[u8]) -> (&[u8], Option<u32>) {
    // IPv6: starts with '[' and has a matching ']'.
    if hp.first() == Some(&b'[')
        && let Some(close) = hp.iter().position(|&c| c == b']')
    {
        let host = &hp[..close + 1];
        // Port only if exactly "]:digits" follows.
        if hp.get(close + 1) == Some(&b':')
            && let Some(port) = parse_port(&hp[close + 2..])
        {
            return (host, Some(port));
        }
        return (host, None);
    }
    // A malformed bracket falls through to the plain-colon path below.

    match hp.iter().position(|&c| c == b':') {
        None => (hp, None),
        Some(colon) => {
            let host = &hp[..colon];
            (host, parse_port(&hp[colon + 1..]))
        }
    }
}

/// Parse a port: all-digits and non-zero => `Some(n)`, else `None`. OTP only
/// accepts the port when the entire remaining run is digits and the value is
/// non-zero (`if (n==0 && port!=0) uri->port = port;`).
fn parse_port(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut port: u32 = 0;
    for &b in bytes {
        port = port.wrapping_mul(10).wrapping_add((b - b'0') as u32);
    }
    if port != 0 { Some(port) } else { None }
}

/// Consume a run of ASCII digits as a decimal integer. Returns the value and
/// the remaining slice, or `None` if no digit was present.
fn take_uint(buf: &[u8]) -> Option<(u32, &[u8])> {
    let end = buf
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(buf.len());
    if end == 0 {
        return None;
    }
    let mut v: u32 = 0;
    for &b in &buf[..end] {
        v = v.wrapping_mul(10).wrapping_add((b - b'0') as u32);
    }
    Some((v, &buf[end..]))
}

/// Skip a run of spaces (SP only, matching OTP's `SP(ptr)` = `*ptr == ' '`).
fn skip_sp(buf: &[u8]) -> &[u8] {
    let end = buf.iter().position(|&b| b != b' ').unwrap_or(buf.len());
    &buf[end..]
}

/// Require at least one SP, then skip the run. `None` if no SP present.
fn take_sp_required(buf: &[u8]) -> Option<&[u8]> {
    if buf.first() != Some(&b' ') {
        return None;
    }
    Some(skip_sp(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The known-header table fixes each header's bit14 `FieldNum` to its
    /// 1-based position. Spot-check the values OTP returned in the empirical
    /// capture (Host=14, User-Agent=24, Server=30, Content-Length=38).
    #[test]
    fn known_header_field_nums_match_otp() {
        assert_eq!(lookup_header("Host"), Some((14, "Host")));
        assert_eq!(lookup_header("User-Agent"), Some((24, "User-Agent")));
        assert_eq!(lookup_header("Server"), Some((30, "Server")));
        assert_eq!(
            lookup_header("Content-Length"),
            Some((38, "Content-Length"))
        );
        // Case-insensitive: lowercase still matches the canonical atom.
        assert_eq!(lookup_header("host"), Some((14, "Host")));
    }

    #[test]
    fn known_methods_match_otp() {
        assert_eq!(lookup_method(b"GET"), Some("GET"));
        assert_eq!(lookup_method(b"OPTIONS"), Some("OPTIONS"));
        assert_eq!(lookup_method(b"TRACE"), Some("TRACE"));
        // Unknown method is not in the table.
        assert_eq!(lookup_method(b"FROBNICATE"), None);
        // Case-sensitive: lowercase get is unknown.
        assert_eq!(lookup_method(b"get"), None);
    }

    #[test]
    fn request_line_abs_path() {
        let (parsed, next) = parse_line(b"GET /path/to?q=1 HTTP/1.1\r\n", HttpState::StartLine);
        assert_eq!(next, HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Request {
                method: Ok("GET"),
                uri: HttpUri::AbsPath(b"/path/to?q=1".to_vec()),
                version: HttpVersion { major: 1, minor: 1 },
            }
        );
    }

    #[test]
    fn request_line_unknown_method_is_string() {
        let (parsed, _) = parse_line(b"FROBNICATE /x HTTP/1.1\r\n", HttpState::StartLine);
        assert_eq!(
            parsed,
            HttpParsed::Request {
                method: Err(b"FROBNICATE".to_vec()),
                uri: HttpUri::AbsPath(b"/x".to_vec()),
                version: HttpVersion { major: 1, minor: 1 },
            }
        );
    }

    #[test]
    fn request_line_http09_no_version() {
        let (parsed, _) = parse_line(b"GET /x\r\n", HttpState::StartLine);
        assert_eq!(
            parsed,
            HttpParsed::Request {
                method: Ok("GET"),
                uri: HttpUri::AbsPath(b"/x".to_vec()),
                version: HttpVersion { major: 0, minor: 9 },
            }
        );
    }

    #[test]
    fn uri_forms_match_otp() {
        assert_eq!(parse_uri(b"*"), HttpUri::Star);
        assert_eq!(parse_uri(b"/"), HttpUri::AbsPath(b"/".to_vec()));
        assert_eq!(
            parse_uri(b"/abs/path"),
            HttpUri::AbsPath(b"/abs/path".to_vec())
        );
        assert_eq!(
            parse_uri(b"http://host.com:8080/p"),
            HttpUri::AbsoluteUri {
                https: false,
                host: b"host.com".to_vec(),
                port: Some(8080),
                path: b"/p".to_vec(),
            }
        );
        assert_eq!(
            parse_uri(b"http://host.com/p"),
            HttpUri::AbsoluteUri {
                https: false,
                host: b"host.com".to_vec(),
                port: None,
                path: b"/p".to_vec(),
            }
        );
        assert_eq!(
            parse_uri(b"https://h/q"),
            HttpUri::AbsoluteUri {
                https: true,
                host: b"h".to_vec(),
                port: None,
                path: b"/q".to_vec(),
            }
        );
        assert_eq!(
            parse_uri(b"ftp:foo"),
            HttpUri::Scheme {
                scheme: b"ftp".to_vec(),
                rest: b"foo".to_vec(),
            }
        );
        assert_eq!(
            parse_uri(b"weirdnoslash"),
            HttpUri::String(b"weirdnoslash".to_vec())
        );
    }

    #[test]
    fn absolute_uri_no_path_defaults_to_slash() {
        // No '/' after host => path defaults to "/".
        assert_eq!(
            parse_uri(b"http://host.com"),
            HttpUri::AbsoluteUri {
                https: false,
                host: b"host.com".to_vec(),
                port: None,
                path: b"/".to_vec(),
            }
        );
    }

    #[test]
    fn status_line_with_phrase() {
        let (parsed, next) = parse_line(b"HTTP/1.1 404 Not Found\r\n", HttpState::StartLine);
        assert_eq!(next, HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Response {
                version: HttpVersion { major: 1, minor: 1 },
                status: 404,
                phrase: b"Not Found".to_vec(),
            }
        );
    }

    #[test]
    fn status_line_empty_phrase() {
        let (parsed, _) = parse_line(b"HTTP/1.0 200 \r\n", HttpState::StartLine);
        assert_eq!(
            parsed,
            HttpParsed::Response {
                version: HttpVersion { major: 1, minor: 0 },
                status: 200,
                phrase: b"".to_vec(),
            }
        );
        // Also accept no trailing SP at all (syntax allows empty phrase).
        let (parsed2, _) = parse_line(b"HTTP/1.0 200\r\n", HttpState::StartLine);
        assert_eq!(
            parsed2,
            HttpParsed::Response {
                version: HttpVersion { major: 1, minor: 0 },
                status: 200,
                phrase: b"".to_vec(),
            }
        );
    }

    #[test]
    fn header_known_carries_field_num_and_original_case() {
        let (parsed, next) = parse_line(b"Host: example.com\r\n", HttpState::Header);
        assert_eq!(next, HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Header {
                field: Ok((14, "Host")),
                reserved: b"Host".to_vec(),
                value: b"example.com".to_vec(),
            }
        );
    }

    #[test]
    fn header_lowercase_known_keeps_original_case_reserved() {
        // OTP: lowercase 'host' still matches 'Host' but Reserved is "host".
        let (parsed, _) = parse_line(b"host: lower.test\r\n", HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Header {
                field: Ok((14, "Host")),
                reserved: b"host".to_vec(),
                value: b"lower.test".to_vec(),
            }
        );
    }

    #[test]
    fn header_unknown_is_string_with_field_num_zero() {
        let (parsed, _) = parse_line(b"X-Custom-Thing: hi there\r\n", HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Header {
                field: Err(b"X-Custom-Thing".to_vec()),
                reserved: b"X-Custom-Thing".to_vec(),
                value: b"hi there".to_vec(),
            }
        );
    }

    #[test]
    fn header_value_leading_ws_stripped_trailing_kept() {
        // OTP strips leading SP after ':' but not trailing.
        let (parsed, _) = parse_line(b"Spaced:   trimmed   \r\n", HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Header {
                field: Err(b"Spaced".to_vec()),
                reserved: b"Spaced".to_vec(),
                value: b"trimmed   ".to_vec(),
            }
        );
    }

    #[test]
    fn header_empty_value() {
        let (parsed, _) = parse_line(b"Empty:\r\n", HttpState::Header);
        assert_eq!(
            parsed,
            HttpParsed::Header {
                field: Err(b"Empty".to_vec()),
                reserved: b"Empty".to_vec(),
                value: b"".to_vec(),
            }
        );
    }

    #[test]
    fn blank_line_is_eoh_and_resets_state() {
        let (parsed, next) = parse_line(b"\r\n", HttpState::Header);
        assert_eq!(parsed, HttpParsed::Eoh);
        // EOH resets to start-line for the next request.
        assert_eq!(next, HttpState::StartLine);
    }

    #[test]
    fn malformed_start_line_is_http_error_with_original_bytes() {
        // OTP returns the ORIGINAL line including CRLF.
        let (parsed, next) = parse_line(b"this is not valid\r\n", HttpState::StartLine);
        assert_eq!(parsed, HttpParsed::Error(b"this is not valid\r\n".to_vec()));
        // State unchanged on error.
        assert_eq!(next, HttpState::StartLine);
    }

    #[test]
    fn ipv6_absolute_uri_with_port() {
        assert_eq!(
            parse_uri(b"http://[::1]:4000/x"),
            HttpUri::AbsoluteUri {
                https: false,
                host: b"[::1]".to_vec(),
                port: Some(4000),
                path: b"/x".to_vec(),
            }
        );
    }
}
