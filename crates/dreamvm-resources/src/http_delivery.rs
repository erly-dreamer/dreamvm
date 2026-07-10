//! Parsed-HTTP delivery model for the `{packet, http | http_bin}` inet modes.
//!
//! A socket in `http`/`http_bin` mode parses ONE HTTP line per packet into a
//! [`HttpParsed`] structure (raw byte slices, mode-agnostic) and then renders it
//! as the Erlang tuple `gen_tcp:recv` / active `{http, S, _}` delivers. The
//! parser itself lives in `dreamvm-bif-inet` (`http_parser.rs`, a faithful port
//! of OTP's `packet_parse_http`); this module owns just the parsed *data model*
//! and the term *build* (`http_*_inetdrv` shapes,
//! `erts/emulator/drivers/common/inet_drv.c`).
//!
//! # Why the data model + build live here (layer placement)
//!
//! These types cross the active-mode reader-task boundary inside a
//! [`crate::socket_delivery::SocketMessage::FramedHttp`]: the reader task
//! (`dreamvm-bif-inet`, layer 6) parses each line but ships the `HttpParsed`
//! structure as raw data, and the `{http_request, ...}` tuple -- with its
//! charlist string fields -- is built at delivery in
//! [`crate::socket_delivery::message_term`], ON the scheduler thread with the
//! owner process's young `Region` installed (task #60). That defers the charlist
//! cons spine off the reader task, where -- with no process arena installed -- it
//! would take the immortal `Box`-RAII fallback the Cheney GC never reclaims (the
//! active-mode analogue of the passive-recv list-mode leak, task #47).
//!
//! `dreamvm-resources` (layer 5) is the lowest crate the producer (bif-inet,
//! layer 6) and the consumer (`dreamvm-sched`, layer 7) both already depend on,
//! so it is the layer-correct home for the shared delivery model -- the same
//! rationale that places [`crate::socket_delivery::SocketMessage`] here. The
//! atoms are built content-addressed via `erly_symbols::Atom` (ADR 0004), the
//! same interner-free pattern the async-BIF trap registry uses for its
//! `{error, closed}` resume term, so this module needs no VM atom table.
//!
//! `http` vs `http_bin` differ only in how string fields render: `http`
//! produces charlists, `http_bin` produces binaries (OTP `http_load_string`,
//! `inet_drv.c:2798`). The parser hands back raw byte slices; the
//! binary-vs-charlist choice lives here, at [`http_parsed_to_term`].

use dreamvm_term::Term;

/// A parsed HTTP version `{Major, Minor}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpVersion {
    /// Major version digit (the `1` of `HTTP/1.1`).
    pub major: u32,
    /// Minor version digit (the trailing `1` of `HTTP/1.1`).
    pub minor: u32,
}

/// A parsed request-URI, mirroring OTP's `PacketHttpURI` cases and the tuple
/// shapes built by `http_load_uri` (`inet_drv.c:2856`). String fields hold raw
/// byte slices so the term-build site can render them as charlist or binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpUri {
    /// `'*'` -- the asterisk-form request target.
    Star,
    /// `{abs_path, Path}`.
    AbsPath(Vec<u8>),
    /// `{absoluteURI, Scheme, Host, Port, Path}` where `Scheme` is `http` or
    /// `https` and `Port` is `Some(n)` or `None` (=> `undefined`).
    AbsoluteUri {
        /// `true` for `https://`, `false` for `http://`.
        https: bool,
        /// Host portion (may be a bracketed IPv6 literal).
        host: Vec<u8>,
        /// Port, or `None` when absent / non-numeric / zero (=> `undefined`).
        port: Option<u32>,
        /// Path portion (defaults to `/` when the URI has none).
        path: Vec<u8>,
    },
    /// `{scheme, Scheme, String}` -- a `scheme:rest` target that is not http(s).
    Scheme {
        /// The scheme bytes before the `:`.
        scheme: Vec<u8>,
        /// The remainder after the `:`.
        rest: Vec<u8>,
    },
    /// A bare string target (no scheme, no leading `/`).
    String(Vec<u8>),
}

/// The result of parsing one HTTP line, structurally matching OTP's five
/// packet callbacks. String fields are raw bytes; the term-build site chooses
/// charlist vs binary by mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpParsed {
    /// `{http_request, Method, Uri, Version}`. `method` is `Ok(atom_name)` for a
    /// known method, `Err(bytes)` for an unknown one.
    Request {
        /// `Ok(name)` for a known method (rendered as an atom), `Err(bytes)`
        /// for an unknown one (rendered as a string).
        method: Result<&'static str, Vec<u8>>,
        /// The parsed request-URI.
        uri: HttpUri,
        /// The `{Major, Minor}` HTTP version.
        version: HttpVersion,
    },
    /// `{http_response, Version, Status, Phrase}`.
    Response {
        /// The `{Major, Minor}` HTTP version.
        version: HttpVersion,
        /// The numeric status code.
        status: u32,
        /// The reason phrase (may be empty).
        phrase: Vec<u8>,
    },
    /// `{http_header, FieldNum, Field, Reserved, Value}`. `field` is
    /// `Ok((field_num, atom_name))` for a known header, `Err(name_bytes)` for
    /// an unknown one (with `FieldNum = 0`). `reserved` is the ORIGINAL-case
    /// header name as received. `value` is the trimmed-leading value bytes.
    Header {
        /// `Ok((field_num, atom_name))` for a known header, `Err(name_bytes)`
        /// for an unknown one (`FieldNum = 0`).
        field: Result<(usize, &'static str), Vec<u8>>,
        /// The ORIGINAL-case header name as received (the `Reserved` field).
        reserved: Vec<u8>,
        /// The header value with leading whitespace trimmed.
        value: Vec<u8>,
    },
    /// `http_eoh` -- the blank line ending the header block.
    Eoh,
    /// `{http_error, Line}` -- a malformed line. `line` is the ORIGINAL line
    /// bytes including any trailing CRLF, exactly as OTP returns them.
    Error(Vec<u8>),
}

/// Build an atom term from a byte string.
///
/// Content-addressed via `erly_symbols::Atom` (ADR 0004) -- no VM atom-table
/// interner needed, the same pattern the async-BIF trap registry uses.
fn http_atom(name: &[u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid ASCII HTTP atom"))
}

/// Render a string field as a charlist (`http`) or a binary (`http_bin`),
/// matching OTP `http_load_string` (`inet_drv.c:2798`).
fn http_string(bytes: &[u8], binary: bool) -> Term {
    if binary {
        Term::binary(bytes.to_vec())
    } else {
        bytes.iter().rev().fold(Term::nil(), |tail, &b| {
            Term::cons(Term::int(b as i64), tail)
        })
    }
}

/// Build the request-URI term per OTP `http_load_uri` (`inet_drv.c:2856`).
fn http_uri_term(uri: &HttpUri, binary: bool) -> Term {
    match uri {
        HttpUri::Star => http_atom(b"*"),
        HttpUri::AbsPath(path) => {
            Term::tuple(vec![http_atom(b"abs_path"), http_string(path, binary)])
        }
        HttpUri::AbsoluteUri {
            https,
            host,
            port,
            path,
        } => {
            let scheme = if *https {
                http_atom(b"https")
            } else {
                http_atom(b"http")
            };
            // Port 0/None renders as the atom 'undefined' (OTP `am_undefined`).
            let port_term = match port {
                Some(p) => Term::int(*p as i64),
                None => http_atom(b"undefined"),
            };
            Term::tuple(vec![
                http_atom(b"absoluteURI"),
                scheme,
                http_string(host, binary),
                port_term,
                http_string(path, binary),
            ])
        }
        HttpUri::Scheme { scheme, rest } => Term::tuple(vec![
            http_atom(b"scheme"),
            http_string(scheme, binary),
            http_string(rest, binary),
        ]),
        HttpUri::String(s) => http_string(s, binary),
    }
}

/// Convert a parsed HTTP line into the Erlang term `gen_tcp:recv` returns (the
/// inner term that `{ok, _}` wraps, or that active mode wraps as
/// `{http, S, _}`). `binary` selects http vs http_bin.
///
/// The active-mode reader (`dreamvm-bif-inet`) ships the [`HttpParsed`] as raw
/// data in [`crate::socket_delivery::SocketMessage::FramedHttp`], and this build
/// runs at delivery with the owner's `Region` installed; the passive `recv` path
/// builds the identical payload in-slot at trap resume. Active `{http, S, P}`
/// and passive `{ok, P}` therefore carry a byte-identical `P`.
pub fn http_parsed_to_term(parsed: &HttpParsed, binary: bool) -> Term {
    match parsed {
        HttpParsed::Request {
            method,
            uri,
            version,
        } => {
            let meth_term = match method {
                Ok(name) => http_atom(name.as_bytes()),
                Err(bytes) => http_string(bytes, binary),
            };
            let version_term = Term::tuple(vec![
                Term::int(version.major as i64),
                Term::int(version.minor as i64),
            ]);
            Term::tuple(vec![
                http_atom(b"http_request"),
                meth_term,
                http_uri_term(uri, binary),
                version_term,
            ])
        }
        HttpParsed::Response {
            version,
            status,
            phrase,
        } => {
            let version_term = Term::tuple(vec![
                Term::int(version.major as i64),
                Term::int(version.minor as i64),
            ]);
            Term::tuple(vec![
                http_atom(b"http_response"),
                version_term,
                Term::int(*status as i64),
                http_string(phrase, binary),
            ])
        }
        HttpParsed::Header {
            field,
            reserved,
            value,
        } => {
            // {http_header, FieldNum, Field, Reserved, Value}
            let (field_num, field_term) = match field {
                Ok((num, atom)) => (*num as i64, http_atom(atom.as_bytes())),
                Err(name) => (0, http_string(name, binary)),
            };
            Term::tuple(vec![
                http_atom(b"http_header"),
                Term::int(field_num),
                field_term,
                http_string(reserved, binary),
                http_string(value, binary),
            ])
        }
        HttpParsed::Eoh => http_atom(b"http_eoh"),
        HttpParsed::Error(line) => {
            Term::tuple(vec![http_atom(b"http_error"), http_string(line, binary)])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    /// Walk a charlist term into the bytes it encodes; panics on a non-charlist.
    fn charlist_bytes(t: &Term) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, tail) => {
                    match h.view() {
                        ReprView::Int(n) => out.push(n as u8),
                        other => panic!("charlist element must be an int, got {other:?}"),
                    }
                    cur = tail.clone();
                }
                other => panic!("expected a proper charlist, got {other:?}"),
            }
        }
        out
    }

    #[test]
    fn http_request_charlist_uri_is_a_string() {
        // `http` (binary = false): the abs_path renders as a charlist, the shape
        // OTP `http` mode delivers.
        let parsed = HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::AbsPath(b"/a/b".to_vec()),
            version: HttpVersion { major: 1, minor: 1 },
        };
        let t = http_parsed_to_term(&parsed, false);
        let ReprView::Tuple(elems) = t.view() else {
            panic!("http_request is a 4-tuple, got {t:?}");
        };
        assert_eq!(elems.len(), 4);
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "http_request")
        );
        assert!(matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "GET"));
        let ReprView::Tuple(uri) = elems[2].view() else {
            panic!("uri is {{abs_path, Path}}, got {:?}", elems[2]);
        };
        assert!(matches!(uri[0].view(), ReprView::Atom(a) if a.atom().as_str() == "abs_path"));
        assert_eq!(
            charlist_bytes(&uri[1]),
            b"/a/b",
            "http mode path is a charlist"
        );
    }

    #[test]
    fn http_bin_request_uri_is_a_binary() {
        // `http_bin` (binary = true): the abs_path renders as a binary.
        let parsed = HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::AbsPath(b"/a/b".to_vec()),
            version: HttpVersion { major: 1, minor: 1 },
        };
        let t = http_parsed_to_term(&parsed, true);
        let ReprView::Tuple(elems) = t.view() else {
            panic!("http_request is a 4-tuple, got {t:?}");
        };
        let ReprView::Tuple(uri) = elems[2].view() else {
            panic!("uri is {{abs_path, Path}}, got {:?}", elems[2]);
        };
        assert!(
            matches!(uri[1].view(), ReprView::Binary(b) if b == b"/a/b"),
            "http_bin mode path is a binary, got {:?}",
            uri[1]
        );
    }

    #[test]
    fn http_eoh_is_a_bare_atom() {
        let t = http_parsed_to_term(&HttpParsed::Eoh, false);
        assert!(matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "http_eoh"));
    }
}
