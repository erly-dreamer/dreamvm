//! Differential battery for `erlang:decode_packet/3`.
//!
//! Every assertion below records the term OTP 29.0.5 returns for the same
//! `(Type, Bin, Opts)` input -- captured by running the BIF under the
//! `mise.toml`-pinned `escript`. The tests assert DREAM produces the same
//! term shape.
//!
//! Terms are compared via [`render`], a small Erlang-ish printer that turns a
//! DREAM [`Term`] into canonical text the way OTP's `~p` would: simple atoms
//! bare and non-simple atoms single-quoted (`'GET'`, `'Content-Type'`),
//! integers plain, tuples `{...}`, charlists `"..."`. Binaries always render
//! in byte form `<<b,b,...>>` so control bytes (CR/LF) are unambiguous in the
//! expected strings -- no escaping games. Each expected string is the OTP term
//! written in that same canonical form.

use super::*;

// ---------------------------------------------------------------------------
// Term rendering: DREAM Term -> canonical text, for differential asserts.
// ---------------------------------------------------------------------------

/// Render a [`Term`] to canonical comparison text. Binaries always use the
/// numeric `<<b,b,..>>` form so CR/LF are visible and unambiguous. Proper
/// integer lists of printable bytes render as charlist strings `".."` (the
/// way OTP prints `http` non-binary string fields); otherwise `[..]`.
fn render(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => render_atom(a.atom().as_str()),
        ReprView::Int(n) => n.to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Binary(b) => render_binary(b),
        ReprView::Tuple(items) => {
            let parts: Vec<String> = items.iter().map(render).collect();
            format!("{{{}}}", parts.join(","))
        }
        ReprView::Cons(_, _) => render_list(t),
        other => format!("<unrenderable {other:?}>"),
    }
}

/// Render an atom the way OTP's `~p` does: bare when it is a simple atom
/// (starts lowercase, then alphanumerics / `_` / `@`), else single-quoted.
fn render_atom(s: &str) -> String {
    let simple = s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
    if simple {
        s.to_string()
    } else {
        format!("'{s}'")
    }
}

/// Binaries as `<<>>` (empty) or `<<b,b,..>>` (numeric byte list).
fn render_binary(b: &[u8]) -> String {
    if b.is_empty() {
        return "<<>>".to_string();
    }
    let parts: Vec<String> = b.iter().map(|c| c.to_string()).collect();
    format!("<<{}>>", parts.join(","))
}

/// Render a cons list. Proper lists of printable bytes become charlist strings
/// (matching how OTP prints `http` non-binary string fields); otherwise `[..]`.
fn render_list(t: &Term) -> String {
    let mut bytes = Vec::new();
    let mut elems = Vec::new();
    let mut cur = t.clone();
    let mut printable = true;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tail) => {
                elems.push(render(h));
                match h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => {
                        let c = n as u8;
                        if c.is_ascii_graphic() || c == b' ' {
                            bytes.push(c);
                        } else {
                            printable = false;
                        }
                    }
                    _ => printable = false,
                }
                cur = tail.clone();
            }
            // Improper list -- fall back to generic rendering.
            _ => return format!("[{}|{}]", elems.join(","), render(&cur)),
        }
    }
    if printable && !bytes.is_empty() {
        format!("\"{}\"", String::from_utf8_lossy(&bytes))
    } else {
        format!("[{}]", elems.join(","))
    }
}

/// Helper: render a byte string as the expected binary text (`<<b,b,..>>`).
/// Keeps the OTP-derived expectations readable for ASCII payloads.
fn bin_text(s: &[u8]) -> String {
    render_binary(s)
}

// ---------------------------------------------------------------------------
// Test driver
// ---------------------------------------------------------------------------

fn binary(s: &[u8]) -> Term {
    Term::binary(s.to_vec())
}

fn type_atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static"))
}

fn opt_packet_size(n: i64) -> Term {
    Term::cons(
        Term::tuple(vec![type_atom("packet_size"), Term::int(n)]),
        Term::nil(),
    )
}

fn opt_line_length(n: i64) -> Term {
    Term::cons(
        Term::tuple(vec![type_atom("line_length"), Term::int(n)]),
        Term::nil(),
    )
}

fn opt_line_delimiter(b: i64) -> Term {
    Term::cons(
        Term::tuple(vec![type_atom("line_delimiter"), Term::int(b)]),
        Term::nil(),
    )
}

/// Run the BIF and assert the rendered result equals the OTP oracle text.
#[track_caller]
fn expect(ty: Term, bin: &[u8], opts: Term, oracle: &str) {
    let got = bif_decode_packet_3_inner(ty, binary(bin), opts).expect("ok term");
    assert_eq!(render(&got), oracle, "input bytes = {bin:?}");
}

/// Run the BIF and assert it raises badarg (matching OTP's `error:badarg`).
#[track_caller]
fn expect_badarg(ty: Term, bin: &[u8], opts: Term) {
    let res = bif_decode_packet_3_inner(ty, binary(bin), opts);
    assert!(res.is_err(), "expected badarg for {bin:?}, got {res:?}");
}

// ===========================================================================
// raw / 0  -- whole buffer, single packet.
// ===========================================================================

#[test]
fn raw_battery() {
    // OTP 29.0.5: {ok,<<"hello">>,<<>>}
    expect(
        type_atom("raw"),
        b"hello",
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(b"hello")),
    );
    expect(
        Term::int(0),
        b"hi",
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(b"hi")),
    );
    // {more,undefined}
    expect(type_atom("raw"), b"", Term::nil(), "{more,undefined}");
}

// ===========================================================================
// Sized 1 / 2 / 4 -- N-byte big-endian length prefix, header stripped.
// ===========================================================================

#[test]
fn sized_battery() {
    // OTP 29.0.5:
    expect(
        Term::int(1),
        &[3, b'a', b'b', b'c', b'x'],
        Term::nil(),
        &format!("{{ok,{},{}}}", bin_text(b"abc"), bin_text(b"x")),
    );
    expect(Term::int(1), b"", Term::nil(), "{more,undefined}");
    expect(Term::int(1), &[5, b'a', b'b'], Term::nil(), "{more,6}");
    expect(
        Term::int(2),
        &[0, 3, b'a', b'b', b'c'],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(b"abc")),
    );
    expect(Term::int(2), &[0], Term::nil(), "{more,undefined}");
    expect(
        Term::int(4),
        &[0, 0, 0, 3, b'a', b'b', b'c', b'd'],
        Term::nil(),
        &format!("{{ok,{},{}}}", bin_text(b"abc"), bin_text(b"d")),
    );
    // Zero-length body is a valid empty packet (not {more,_}).
    expect(Term::int(1), &[0], Term::nil(), "{ok,<<>>,<<>>}");
    expect(
        Term::int(1),
        &[0, b'x'],
        Term::nil(),
        &format!("{{ok,<<>>,{}}}", bin_text(b"x")),
    );
    // {more, N} reports the *total* needed (header + body).
    expect(Term::int(2), &[0, 10, b'a'], Term::nil(), "{more,12}");
}

#[test]
fn sized_packet_size_caps_body_not_total() {
    // packet_size limits plen (body), not header+body. OTP `remain:` label.
    // OTP 29.0.5: {error,invalid}
    let mut buf = vec![10u8];
    buf.extend_from_slice(b"0123456789");
    expect(Term::int(1), &buf, opt_packet_size(5), "{error,invalid}");
    // Exactly at the limit is accepted.
    expect(
        Term::int(1),
        &[5, b'0', b'1', b'2', b'3', b'4'],
        opt_packet_size(5),
        &format!("{{ok,{},<<>>}}", bin_text(b"01234")),
    );
    expect(
        Term::int(1),
        &[5, b'0', b'1', b'2', b'3', b'4'],
        opt_packet_size(4),
        "{error,invalid}",
    );
    // packet_size fires on a still-incomplete buffer once plen is known.
    expect(
        Term::int(2),
        &[0, 10, b'a'],
        opt_packet_size(5),
        "{error,invalid}",
    );
    // 4-byte over-limit.
    expect(
        Term::int(4),
        &[0, 0, 0, 5, b'0', b'1', b'2', b'3', b'4'],
        opt_packet_size(4),
        "{error,invalid}",
    );
}

// ===========================================================================
// sunrm / asn1 / cdr / fcgi / tpkt -- binary-header types, body "as is".
// These were previously {error,invalid} stubs; OTP decodes them.
// ===========================================================================

#[test]
fn sunrm_battery() {
    // OTP 29.0.5: 4-byte length, high bit = record marker (masked), header kept.
    expect(
        type_atom("sunrm"),
        &[0, 0, 0, 3, b'a', b'b', b'c'],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[0, 0, 0, 3, 97, 98, 99])),
    );
    expect(
        type_atom("sunrm"),
        &[0, 0, 0, 3, b'a'],
        Term::nil(),
        "{more,7}",
    );
    expect(
        type_atom("sunrm"),
        &[128, 0, 0, 3, b'a', b'b', b'c'],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[128, 0, 0, 3, 97, 98, 99])),
    );
    expect(
        type_atom("sunrm"),
        &[128, 0, 0, 10, b'a'],
        Term::nil(),
        "{more,14}",
    );
}

#[test]
fn asn1_battery() {
    // OTP 29.0.5: short-form length, whole TLV returned as-is.
    expect(
        type_atom("asn1"),
        &[48, 2, 1, 2],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[48, 2, 1, 2])),
    );
    expect(
        type_atom("asn1"),
        &[4, 3, b'a', b'b', b'c'],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[4, 3, 97, 98, 99])),
    );
    expect(
        type_atom("asn1"),
        &[4, 3, b'a', b'b'],
        Term::nil(),
        "{more,5}",
    );
    // Long-form length (0x81 = 1 length byte follows).
    expect(
        type_atom("asn1"),
        &[48, 129, 5, 1, 2, 3, 4, 5],
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[48, 129, 5, 1, 2, 3, 4, 5])),
    );
    expect(type_atom("asn1"), &[48], Term::nil(), "{more,undefined}");
    expect(type_atom("asn1"), b"", Term::nil(), "{more,undefined}");
}

#[test]
fn cdr_battery() {
    // OTP 29.0.5: 12-byte GIOP header, big-endian message size, whole msg.
    let pkt = [b'G', b'I', b'O', b'P', 1, 0, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4];
    expect(
        type_atom("cdr"),
        &pkt,
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&pkt)),
    );
    // Short header -> more.
    expect(type_atom("cdr"), b"GIOP", Term::nil(), "{more,undefined}");
    // Bad magic -> error.
    expect(
        type_atom("cdr"),
        &[b'X', b'I', b'O', b'P', 1, 0, 0, 0, 0, 0, 0, 4],
        Term::nil(),
        "{error,invalid}",
    );
}

#[test]
fn fcgi_battery() {
    // OTP 29.0.5: 8-byte header, content+padding length, padding stripped from
    // the body tail. Header is kept. (Here padding = 0, so whole 16 bytes.)
    let pkt = [1, 1, 0, 1, 0, 8, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    expect(
        type_atom("fcgi"),
        &pkt,
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&pkt)),
    );
    expect(type_atom("fcgi"), &[0], Term::nil(), "{more,undefined}");
    // Wrong version byte -> error.
    expect(
        type_atom("fcgi"),
        &[2, 1, 0, 1, 0, 8, 0, 0],
        Term::nil(),
        "{error,invalid}",
    );
}

#[test]
fn tpkt_battery() {
    // OTP 29.0.5: version 3, reserved, 2-byte total length (header included).
    let pkt = [3, 0, 0, 6, b'a', b'b'];
    expect(
        type_atom("tpkt"),
        &pkt,
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(&[3, 0, 0, 6, 97, 98])),
    );
    expect(
        type_atom("tpkt"),
        &[3, 0, 0, 8, b'a', b'b'],
        Term::nil(),
        "{more,8}",
    );
    expect(
        type_atom("tpkt"),
        &[3, 0, 0, 0],
        Term::nil(),
        "{error,invalid}",
    );
    // Wrong version byte -> error.
    expect(
        type_atom("tpkt"),
        &[4, 0, 0, 6],
        Term::nil(),
        "{error,invalid}",
    );
}

#[test]
fn ssl_tls_record_and_v2_hello() {
    // Pinned OTP 29.0.5: a TLS record leaves its body intact; an SSLv2
    // client hello is rewritten to a four-byte handshake header.
    expect(
        type_atom("ssl_tls"),
        &[22, 3, 3, 0, 2, 1, 2, 9],
        Term::nil(),
        "{ok,{ssl_tls,[],22,{3,3},<<1,2>>},<<9>>}",
    );
    expect(
        type_atom("ssl_tls"),
        &[0x80, 8, 1, 46, 224, 101, 22, 203, 54, 175, 123],
        Term::nil(),
        "{ok,{ssl_tls,[],22,{46,224},<<1,0,0,7,46,224,101,22,203,54,175>>},<<123>>}",
    );
}

// ===========================================================================
// line -- delimiter-terminated, with line_length / packet_size / delimiter.
// ===========================================================================

#[test]
fn line_battery() {
    // OTP 29.0.5: newline included in the packet.
    expect(
        type_atom("line"),
        b"hello\nworld",
        Term::nil(),
        &format!("{{ok,{},{}}}", bin_text(b"hello\n"), bin_text(b"world")),
    );
    expect(type_atom("line"), b"hello", Term::nil(), "{more,undefined}");
    expect(
        type_atom("line"),
        b"\n",
        Term::nil(),
        &format!("{{ok,{},<<>>}}", bin_text(b"\n")),
    );
    expect(
        type_atom("line"),
        b"abc\ndef\n",
        Term::nil(),
        &format!("{{ok,{},{}}}", bin_text(b"abc\n"), bin_text(b"def\n")),
    );
}

#[test]
fn line_length_truncation() {
    // OTP 29.0.5: line_length splits over-long lines, delimiter stays in Rest.
    expect(
        type_atom("line"),
        b"toolong\n",
        opt_line_length(3),
        &format!("{{ok,{},{}}}", bin_text(b"too"), bin_text(b"long\n")),
    );
    expect(
        type_atom("line"),
        b"ab\ncd",
        opt_line_length(3),
        &format!("{{ok,{},{}}}", bin_text(b"ab\n"), bin_text(b"cd")),
    );
    // No delimiter yet but buffer reached line_length -> forced split.
    expect(
        type_atom("line"),
        b"abcdefgh",
        opt_line_length(3),
        &format!("{{ok,{},{}}}", bin_text(b"abc"), bin_text(b"defgh")),
    );
    // Below line_length, no delimiter -> more.
    expect(
        type_atom("line"),
        b"ab",
        opt_line_length(3),
        "{more,undefined}",
    );
    // Exactly line_length, no delimiter -> split into empty rest.
    expect(
        type_atom("line"),
        b"abc",
        opt_line_length(3),
        &format!("{{ok,{},<<>>}}", bin_text(b"abc")),
    );
    // Line shorter than line_length but delimited at boundary.
    expect(
        type_atom("line"),
        b"abc\n",
        opt_line_length(3),
        &format!("{{ok,{},{}}}", bin_text(b"abc"), bin_text(b"\n")),
    );
    expect(
        type_atom("line"),
        b"abcd\n",
        opt_line_length(3),
        &format!("{{ok,{},{}}}", bin_text(b"abc"), bin_text(b"d\n")),
    );
}

#[test]
fn line_packet_size() {
    // OTP 29.0.5: packet_size errors when the line (incl. delimiter) > limit.
    expect(
        type_atom("line"),
        b"abcdef",
        opt_packet_size(3),
        "{error,invalid}",
    );
    expect(
        type_atom("line"),
        b"abcdef\n",
        opt_packet_size(3),
        "{error,invalid}",
    );
    // At/under the limit is accepted (delimiter counts toward length).
    expect(
        type_atom("line"),
        b"ab\n",
        opt_packet_size(3),
        &format!("{{ok,{},<<>>}}", bin_text(b"ab\n")),
    );
    expect(
        type_atom("line"),
        b"abc\n",
        opt_packet_size(3),
        "{error,invalid}",
    );
}

#[test]
fn line_custom_delimiter() {
    // OTP 29.0.5: line_delimiter overrides `\n`; delimiter included in packet.
    expect(
        type_atom("line"),
        b"abc;def",
        opt_line_delimiter(b';' as i64),
        &format!("{{ok,{},{}}}", bin_text(b"abc;"), bin_text(b"def")),
    );
}

// ===========================================================================
// http / http_bin -- request line and status line.
// ===========================================================================

#[test]
fn http_request_line_binary_form() {
    // OTP 29.0.5:
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/1.1\r\nrest",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,1}}}},{}}}",
            bin_text(b"/foo"),
            bin_text(b"rest")
        ),
    );
    // Unknown method -> binary (http_bin).
    expect(
        type_atom("http_bin"),
        b"PATCH /x HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,{},{{abs_path,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"PATCH"),
            bin_text(b"/x")
        ),
    );
    // No CRLF yet -> {more, undefined}.
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/1.1",
        Term::nil(),
        "{more,undefined}",
    );
    // OPTIONS * -> the '*' atom request target.
    expect(
        type_atom("http_bin"),
        b"OPTIONS * HTTP/1.1\r\n",
        Term::nil(),
        "{ok,{http_request,'OPTIONS','*',{1,1}},<<>>}",
    );
    // Lowercase method is not in the table -> binary, still a valid request.
    expect(
        type_atom("http_bin"),
        b"get /foo HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,{},{{abs_path,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"get"),
            bin_text(b"/foo")
        ),
    );
    // Multiple spaces between tokens are skipped.
    expect(
        type_atom("http_bin"),
        b"GET  /foo HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"/foo")
        ),
    );
    // Version digits are parsed as written (no clamping).
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/1.10\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,10}}}},<<>>}}",
            bin_text(b"/foo")
        ),
    );
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/9.9\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{9,9}}}},<<>>}}",
            bin_text(b"/foo")
        ),
    );
}

#[test]
fn http_request_line_charlist_form() {
    // OTP 29.0.5: http (non-binary) emits string fields as charlists.
    expect(
        type_atom("http"),
        b"GET /foo HTTP/1.1\r\n",
        Term::nil(),
        "{ok,{http_request,'GET',{abs_path,\"/foo\"},{1,1}},<<>>}",
    );
    expect(
        type_atom("http"),
        b"PATCH /x HTTP/1.1\r\n",
        Term::nil(),
        "{ok,{http_request,\"PATCH\",{abs_path,\"/x\"},{1,1}},<<>>}",
    );
}

#[test]
fn http_request_target_variants() {
    // OTP 29.0.5: absoluteURI, scheme, and the {0,9} lenient forms.
    expect(
        type_atom("http_bin"),
        b"GET http://example.com/path HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{absoluteURI,http,{},undefined,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"example.com"),
            bin_text(b"/path")
        ),
    );
    expect(
        type_atom("http_bin"),
        b"GET http://example.com:8080/path HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{absoluteURI,http,{},8080,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"example.com"),
            bin_text(b"/path")
        ),
    );
    expect(
        type_atom("http_bin"),
        b"GET http://[FEDC:BA98:7654:3210:FEDC:BA98:7654:3210]:4000/echo_components HTTP/1.1\r\nhost: orange\r\n\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{absoluteURI,http,{},4000,{}}},{{1,1}}}},{}}}",
            bin_text(b"[FEDC:BA98:7654:3210:FEDC:BA98:7654:3210]"),
            bin_text(b"/echo_components"),
            bin_text(b"host: orange\r\n\r\n")
        ),
    );
    // No path -> default "/".
    expect(
        type_atom("http_bin"),
        b"GET http://example.com HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{absoluteURI,http,{},undefined,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"example.com"),
            bin_text(b"/")
        ),
    );
    // CONNECT host:port -> {scheme, Host, Port}.
    expect(
        type_atom("http_bin"),
        b"CONNECT example.com:443 HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,{},{{scheme,{},{}}},{{1,1}}}},<<>>}}",
            bin_text(b"CONNECT"),
            bin_text(b"example.com"),
            bin_text(b"443")
        ),
    );
    // Query string stays part of the abs_path.
    expect(
        type_atom("http_bin"),
        b"GET /a%20b?x=1 HTTP/1.0\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,0}}}},<<>>}}",
            bin_text(b"/a%20b?x=1")
        ),
    );
    // Two-token line (no version) -> {0,9}, bare-string URI (no abs_path).
    expect(
        type_atom("http_bin"),
        b"GET line\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,'GET',{},{{0,9}}}},<<>>}}",
            bin_text(b"line")
        ),
    );
}

#[test]
fn http_request_line_errors() {
    // OTP 29.0.5: lenient 2-token line -> {0,9}, bare-string URI.
    expect(
        type_atom("http_bin"),
        b"garbage line\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_request,{},{},{{0,9}}}},<<>>}}",
            bin_text(b"garbage"),
            bin_text(b"line")
        ),
    );
    // Single token, no SP -> http_error (full line incl. CRLF).
    expect(
        type_atom("http_bin"),
        b"ONEWORD\r\n",
        Term::nil(),
        &format!("{{ok,{{http_error,{}}},<<>>}}", bin_text(b"ONEWORD\r\n")),
    );
    // Lowercase version protocol -> http_error.
    expect(
        type_atom("http_bin"),
        b"GET /foo http/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_error,{}}},<<>>}}",
            bin_text(b"GET /foo http/1.1\r\n")
        ),
    );
    // Wrong protocol name -> http_error.
    expect(
        type_atom("http_bin"),
        b"GET /foo XYZ/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_error,{}}},<<>>}}",
            bin_text(b"GET /foo XYZ/1.1\r\n")
        ),
    );
    // Version missing minor -> http_error.
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_error,{}}},<<>>}}",
            bin_text(b"GET /foo HTTP/1\r\n")
        ),
    );
    // Bare CRLF at request stage -> http_error (no method).
    expect(
        type_atom("http_bin"),
        b"\r\n",
        Term::nil(),
        &format!("{{ok,{{http_error,{}}},<<>>}}", bin_text(b"\r\n")),
    );
}

#[test]
fn http_status_line() {
    // OTP 29.0.5: lines starting "HTTP/" are responses.
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 200 OK\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_response,{{1,1}},200,{}}},<<>>}}",
            bin_text(b"OK")
        ),
    );
    expect(
        type_atom("http"),
        b"HTTP/1.1 200 OK\r\n",
        Term::nil(),
        "{ok,{http_response,{1,1},200,\"OK\"},<<>>}",
    );
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 404 Not Found\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_response,{{1,1}},404,{}}},<<>>}}",
            bin_text(b"Not Found")
        ),
    );
    // Empty reason phrase is allowed.
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 200\r\n",
        Term::nil(),
        "{ok,{http_response,{1,1},200,<<>>},<<>>}",
    );
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 200 \r\n",
        Term::nil(),
        "{ok,{http_response,{1,1},200,<<>>},<<>>}",
    );
    // Non-numeric status -> http_error.
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 abc OK\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_error,{}}},<<>>}}",
            bin_text(b"HTTP/1.1 abc OK\r\n")
        ),
    );
    // Version-only -> http_error.
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1\r\n",
        Term::nil(),
        &format!("{{ok,{{http_error,{}}},<<>>}}", bin_text(b"HTTP/1.1\r\n")),
    );
    // The response leaves the rest of the buffer intact.
    expect(
        type_atom("http_bin"),
        b"HTTP/1.1 200 OK\r\nGET / HTTP/1.1\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_response,{{1,1}},200,{}}},{}}}",
            bin_text(b"OK"),
            bin_text(b"GET / HTTP/1.1\r\n")
        ),
    );
}

#[test]
fn http_packet_size_boundary() {
    // OTP 29.0.5: packet_size caps the whole line length (incl. CRLF).
    // "GET / HTTP/1.1\r\n" is 16 bytes.
    expect(
        type_atom("http_bin"),
        b"GET / HTTP/1.1\r\n",
        opt_packet_size(16),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,1}}}},<<>>}}",
            bin_text(b"/")
        ),
    );
    expect(
        type_atom("http_bin"),
        b"GET / HTTP/1.1\r\n",
        opt_packet_size(15),
        "{error,invalid}",
    );
    expect(
        type_atom("http_bin"),
        b"GET /foo HTTP/1.1\r\n",
        opt_packet_size(5),
        "{error,invalid}",
    );
}

// ===========================================================================
// httph / httph_bin -- header lines, the {more,_} folding subtlety, http_eoh.
// ===========================================================================

#[test]
fn httph_needs_trailing_byte_after_crlf() {
    // THE key OTP subtlety: a header whose terminating CRLF is the last byte
    // returns {more, undefined} -- OTP cannot yet rule out a folded line.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"Host: example.com\r\n",
        Term::nil(),
        "{more,undefined}",
    );
    expect(
        type_atom("httph"),
        b"Host: example.com\r\n",
        Term::nil(),
        "{more,undefined}",
    );
    expect(
        type_atom("httph_bin"),
        b"X-Custom: value\r\n",
        Term::nil(),
        "{more,undefined}",
    );
    expect(
        type_atom("httph_bin"),
        b"Content-Length: 42\r\n",
        Term::nil(),
        "{more,undefined}",
    );
    expect(
        type_atom("httph_bin"),
        b"Partial-Header: incomp",
        Term::nil(),
        "{more,undefined}",
    );
}

#[test]
fn httph_known_header_with_trailing_byte() {
    // With a byte after the CRLF, the header is complete. Host -> index 14.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"Host: example.com\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,14,'Host',{},{}}},{}}}",
            bin_text(b"Host"),
            bin_text(b"example.com"),
            bin_text(b"X")
        ),
    );
    expect(
        type_atom("httph"),
        b"Host: example.com\r\nX",
        Term::nil(),
        "{ok,{http_header,14,'Host',\"Host\",\"example.com\"},<<88>>}",
    );
    // Followed by a blank line is also "complete" (next byte is \r, not SP).
    expect(
        type_atom("httph_bin"),
        b"Host: example.com\r\n\r\n",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,14,'Host',{},{}}},{}}}",
            bin_text(b"Host"),
            bin_text(b"example.com"),
            bin_text(b"\r\n")
        ),
    );
    // Content-Type at index 42, no space after colon.
    expect(
        type_atom("httph_bin"),
        b"Content-Type:text/html\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,42,'Content-Type',{},{}}},{}}}",
            bin_text(b"Content-Type"),
            bin_text(b"text/html"),
            bin_text(b"X")
        ),
    );
}

#[test]
fn httph_unknown_header() {
    // Unknown header -> bit 0; Name (3rd element) is title-cased; Oname (4th)
    // preserves the raw wire bytes.  OTP 29.0.5 applies
    // `http_header_title_case` (erl_bif_port.c / packet_parser.c) to Name.
    //
    // Case 1: already-title-cased input ("X-Custom") -- Name == Oname.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"X-Custom: value\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"X-Custom"),
            bin_text(b"X-Custom"),
            bin_text(b"value"),
            bin_text(b"X")
        ),
    );
    expect(
        type_atom("httph"),
        b"X-Custom: value\r\nX",
        Term::nil(),
        "{ok,{http_header,0,\"X-Custom\",\"X-Custom\",\"value\"},<<88>>}",
    );
    expect(
        type_atom("httph"),
        b"Content--Type: value\r\nX",
        Term::nil(),
        "{ok,{http_header,0,\"Content--type\",\"Content--Type\",\"value\"},<<88>>}",
    );
    expect(
        type_atom("httph"),
        b"Content---Type: value\r\nX",
        Term::nil(),
        "{ok,{http_header,0,\"Content---Type\",\"Content---Type\",\"value\"},<<88>>}",
    );

    // Case 2: all-uppercase wire bytes ("AB-CD") -> Name is title-cased
    // ("Ab-Cd"), Oname preserves the original ("AB-CD").
    // OTP 29.0.5 emits Name = <<"Ab-Cd">>, Oname = <<"AB-CD">>.
    expect(
        type_atom("httph_bin"),
        b"AB-CD: test\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"Ab-Cd"),
            bin_text(b"AB-CD"),
            bin_text(b"test"),
            bin_text(b"X")
        ),
    );

    // Case 3: all-lowercase wire bytes ("x-request-id") -> Name title-cased.
    // OTP 29.0.5 emits Name = <<"X-Request-Id">>, Oname = <<"x-request-id">>.
    expect(
        type_atom("httph_bin"),
        b"x-request-id: abc123\r\nY",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"X-Request-Id"),
            bin_text(b"x-request-id"),
            bin_text(b"abc123"),
            bin_text(b"Y")
        ),
    );

    // Case 4: single-word uppercase-only ("TE") -> title-cased ("Te").
    // OTP 29.0.5 emits Name = <<"Te">>, Oname = <<"TE">>.
    expect(
        type_atom("httph_bin"),
        b"TE: deflate\r\nZ",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"Te"),
            bin_text(b"TE"),
            bin_text(b"deflate"),
            bin_text(b"Z")
        ),
    );
}

#[test]
fn httph_oname_preserves_original_case() {
    // Known header with lowercase wire bytes: name -> canonical atom, but
    // oname -> the original raw bytes. (Needs a trailing byte to complete.)
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"host: x\r\nY",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,14,'Host',{},{}}},{}}}",
            bin_text(b"host"),
            bin_text(b"x"),
            bin_text(b"Y")
        ),
    );
    expect(
        type_atom("httph_bin"),
        b"WWW-Authenticate: Basic\r\nY",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,33,'Www-Authenticate',{},{}}},{}}}",
            bin_text(b"WWW-Authenticate"),
            bin_text(b"Basic"),
            bin_text(b"Y")
        ),
    );
}

#[test]
fn httph_value_whitespace() {
    // OTP only strips leading SP/TAB after the colon; trailing whitespace in
    // the value is preserved.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"X-Foo:   spaced   \r\nZ",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"X-Foo"),
            bin_text(b"X-Foo"),
            bin_text(b"spaced   "),
            bin_text(b"Z")
        ),
    );
    // Tab after colon, then value.
    expect(
        type_atom("httph_bin"),
        b"X-Y:\tvalue\r\nZ",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"X-Y"),
            bin_text(b"X-Y"),
            bin_text(b"value"),
            bin_text(b"Z")
        ),
    );
    // Empty value.
    expect(
        type_atom("httph_bin"),
        b"X-Y:\r\nZ",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},<<>>}},{}}}",
            bin_text(b"X-Y"),
            bin_text(b"X-Y"),
            bin_text(b"Z")
        ),
    );
}

#[test]
fn httph_folded_continuation() {
    // A folded value (CRLF followed by SP/TAB) is one header; the embedded
    // CRLF + leading whitespace stay in the value verbatim.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"Folded: line1\r\n  line2\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"Folded"),
            bin_text(b"Folded"),
            bin_text(b"line1\r\n  line2"),
            bin_text(b"X")
        ),
    );
    expect(
        type_atom("httph_bin"),
        b"Folded: a\r\n\tb\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_header,0,{},{},{}}},{}}}",
            bin_text(b"Folded"),
            bin_text(b"Folded"),
            bin_text(b"a\r\n\tb"),
            bin_text(b"X")
        ),
    );
}

#[test]
fn httph_eoh_and_errors() {
    // Blank line at the head -> http_eoh.
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"\r\nrest",
        Term::nil(),
        &format!("{{ok,http_eoh,{}}}", bin_text(b"rest")),
    );
    // A line with no colon -> {http_error, Line} (CRLF kept).
    expect(
        type_atom("httph_bin"),
        b"NoColonHeader\r\nX",
        Term::nil(),
        &format!(
            "{{ok,{{http_error,{}}},{}}}",
            bin_text(b"NoColonHeader\r\n"),
            bin_text(b"X")
        ),
    );
    // packet_size caps the header line length.
    expect(
        type_atom("httph_bin"),
        b"Host: example.com\r\nX",
        opt_packet_size(5),
        "{error,invalid}",
    );
}

#[test]
fn httph_blank_line_at_end_of_buffer_is_eoh() {
    // REGRESSION GUARD. The trailing `\r\n\r\n` of every complete HTTP request
    // leaves a final buffer that is *exactly* the blank line. OTP's blank-line
    // short-circuit (packet_parser.c:398) decodes that to http_eoh even though
    // its newline is the last byte -- a blank line can never be a folded
    // continuation. A prior rewrite omitted this guard and returned
    // {more, undefined} here, so Bandit's header read loop blocked forever
    // waiting for http_eoh -> `Bandit.TransportError: timeout`.
    //
    // OTP 29.0.5:
    expect(
        type_atom("httph_bin"),
        b"\r\n",
        Term::nil(),
        "{ok,http_eoh,<<>>}",
    );
    expect(
        type_atom("httph"),
        b"\r\n",
        Term::nil(),
        "{ok,http_eoh,<<>>}",
    );
    expect(
        type_atom("httph_bin"),
        b"\n",
        Term::nil(),
        "{ok,http_eoh,<<>>}",
    );
    // The short-circuit also bypasses packet_size: OTP returns http_eoh even
    // with a packet_size smaller than the blank line.
    expect(
        type_atom("httph_bin"),
        b"\r\n",
        opt_packet_size(1),
        "{ok,http_eoh,<<>>}",
    );
}

#[test]
fn bandit_request_walk_matches_otp() {
    // Mirrors Bandit/Thousand Island's exact decode_packet call sequence:
    // one :http_bin request-line decode, then :httph_bin header decodes
    // until {ok, :http_eoh, _}, each fed the `rest` of the previous call.
    // Every expected term below is the OTP 29.0.5 oracle for the same input.
    // Header names arrive lower-case on the wire (HTTP/2-style) but resolve to
    // the canonical known-header atom; the oname preserves the wire bytes.
    let size = opt_packet_size(10_000);

    // Step 1: request line. The rest carries the entire header block + the
    // terminating blank line, exactly as Bandit's single recv would deliver it.
    expect(
        type_atom("http_bin"),
        b"GET / HTTP/1.1\r\nhost: localhost\r\nuser-agent: test\r\naccept: */*\r\n\r\n",
        size.clone(),
        &format!(
            "{{ok,{{http_request,'GET',{{abs_path,{}}},{{1,1}}}},{}}}",
            bin_text(b"/"),
            bin_text(b"host: localhost\r\nuser-agent: test\r\naccept: */*\r\n\r\n"),
        ),
    );

    // Step 2: Host header (known, index 14; oname keeps wire case `host`).
    expect(
        type_atom("httph_bin"),
        b"host: localhost\r\nuser-agent: test\r\naccept: */*\r\n\r\n",
        size.clone(),
        &format!(
            "{{ok,{{http_header,14,'Host',{},{}}},{}}}",
            bin_text(b"host"),
            bin_text(b"localhost"),
            bin_text(b"user-agent: test\r\naccept: */*\r\n\r\n"),
        ),
    );

    // Step 3: User-Agent header (known, index 24).
    expect(
        type_atom("httph_bin"),
        b"user-agent: test\r\naccept: */*\r\n\r\n",
        size.clone(),
        &format!(
            "{{ok,{{http_header,24,'User-Agent',{},{}}},{}}}",
            bin_text(b"user-agent"),
            bin_text(b"test"),
            bin_text(b"accept: */*\r\n\r\n"),
        ),
    );

    // Step 4: Accept header (known, index 8). The rest is now the blank line.
    expect(
        type_atom("httph_bin"),
        b"accept: */*\r\n\r\n",
        size.clone(),
        &format!(
            "{{ok,{{http_header,8,'Accept',{},{}}},{}}}",
            bin_text(b"accept"),
            bin_text(b"*/*"),
            bin_text(b"\r\n"),
        ),
    );

    // Step 5: the trailing blank line -> http_eoh. This is the call the prior
    // regression broke; without the fix Bandit would loop on {more, undefined}.
    expect(type_atom("httph_bin"), b"\r\n", size, "{ok,http_eoh,<<>>}");
}

// ===========================================================================
// Bad packet types / options -> badarg (matches OTP error:badarg).
// ===========================================================================

#[test]
fn bad_type_is_badarg() {
    // OTP 29.0.5: an unknown integer or atom type raises error:badarg.
    expect_badarg(Term::int(3), b"x", Term::nil());
    expect_badarg(type_atom("foo"), b"x", Term::nil());
}

#[test]
fn bad_option_is_badarg() {
    // A non-tuple option or unknown key is a badarg (OTP's default:
    // BIF_ERROR(BADARG) in the option loop).
    let bad_key = Term::cons(
        Term::tuple(vec![type_atom("bogus"), Term::int(5)]),
        Term::nil(),
    );
    expect_badarg(Term::int(1), &[1, b'a'], bad_key);
    let not_tuple = Term::cons(type_atom("oops"), Term::nil());
    expect_badarg(Term::int(1), &[1, b'a'], not_tuple);
}
