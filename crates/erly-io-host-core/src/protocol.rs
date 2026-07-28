//! io_protocol request decoder.
//!
//! The OTP io_protocol sends `{io_request, FromPid, ReplyAs, Request}` to the
//! group-leader pid. This module decodes the outer envelope and the `Request`
//! field into typed Rust values.
//!
//! Reference: `stdlib/src/io.erl:1668` (sender side) and
//! `kernel/src/group.erl` (receiver side).

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// A decoded io_protocol request.
///
/// Each variant corresponds to one OTP io request shape that this host
/// handles. Unrecognised shapes are surfaced as [`IoRequest::Other`] so the
/// caller can observe them.
///
/// # OTP references
///
/// - `{put_chars, Encoding, Chars}`: `io.erl:175-179`, `group.erl:618-647`
/// - `{get_chars, Encoding, Prompt, N}`: `io.erl:357-360`
/// - `{requests, RequestList}`: `io.erl:1695-1731` (batch)
/// - `{get_until, ...}`: `io.erl:1774-1790`
#[derive(Debug, Clone)]
pub enum IoRequest {
    /// `{put_chars, Encoding, Chars}`, `{put_chars, Chars}`, or
    /// `{put_chars, Encoding, Module, Function, Args}`.
    ///
    /// The most common io request; produced by `io:format/2`, `io:write/2`,
    /// `io:put_chars/2`, and `io:nl/1`.
    ///
    /// `encoding` is typically the atom `unicode` or `latin1`; `None` for the
    /// legacy 2-element form.
    PutChars {
        /// Encoding atom (e.g. `unicode`, `latin1`), or `None` for the legacy
        /// 2-element form `{put_chars, Chars}`.
        encoding: Option<Term>,
        /// The text to write, decoded from the OTP charlist or binary.
        text: String,
    },
    /// A `put_chars` request whose chardata or MFA render failed to decode.
    ///
    /// OTP replies with a specific error reason rather than the generic
    /// `{error, request}`:
    ///
    /// - Chardata decode failure (`{put_chars, Enc, Chars}` where
    ///   `unicode:characters_to_binary` would fail): OTP replies
    ///   `{error, {put_chars, Enc, Chars}}`. `error_reason` carries the
    ///   3-tuple `{put_chars, Enc, Chars}`.
    ///   Reference: `group.erl:618-624`.
    ///
    /// - MFA render failure (`{put_chars, Enc, M, F, As}` where
    ///   `apply(M, F, As)` or the subsequent utf8 conversion fails): OTP
    ///   replies `{error, F}` (the function atom). `error_reason` carries the
    ///   function atom.
    ///   Reference: `group.erl:637` and `group.erl:646`.
    PutCharsFailed {
        /// The term to use as the error reason in `{error, Reason}`.
        error_reason: Term,
    },
    /// `{requests, [Request]}` -- a batch of io requests.
    ///
    /// The host processes each sub-request individually in order; on the first
    /// failure it stops and replies with that sub-request's error, never
    /// attempting any subsequent sub-request. This mirrors OTP's
    /// `putc_requests/4` short-circuit at `group.erl:669-678`.
    ///
    /// The `requests` field holds the decoded sub-requests. The host calls
    /// `IoSink::handle` for each sub-request individually (not once for the
    /// `Requests` variant itself) and stops at the first failure. Caller
    /// sinks therefore see individual `PutChars` / `Other` events, not a
    /// single `Requests` event.
    Requests {
        /// The sub-requests (recursively decoded).
        requests: Vec<IoRequest>,
    },
    /// An io request shape this decoder does not recognise.
    ///
    /// The raw OTP term is preserved for caller inspection. The host
    /// replies `{error, request}` for these.
    Other(Term),
}

impl IoRequest {
    pub(crate) fn is_supported(&self) -> bool {
        match self {
            IoRequest::PutChars { .. } => true,
            IoRequest::PutCharsFailed { .. } => false,
            IoRequest::Requests { requests } => requests.iter().all(IoRequest::is_supported),
            IoRequest::Other(_) => false,
        }
    }
}

/// Decoded outer io_protocol envelope.
pub(crate) struct IoEnvelope {
    /// The pid that sent the io_request (should receive the io_reply).
    pub from: Pid,
    /// The arbitrary correlation term to echo in the io_reply.
    pub reply_as: Term,
    /// The decoded request.
    pub request: IoRequest,
}

/// Try to decode a raw `Term` as an `{io_request, From, ReplyAs, Request}` envelope.
///
/// Returns `None` only when the term is not a recognizable io_request
/// envelope (wrong tag, wrong outer shape, or a non-pid `From`). In that
/// case the caller correctly ignores the message.
///
/// When the envelope is recognizable (`io_request` atom + pid From) but the
/// `Request` body is unrecognized, this still returns
/// `Some(IoEnvelope { request: IoRequest::Other(..) })` so that
/// `handle_event` replies `{error, request}` rather than silently dropping
/// the message. OTP's `group.erl:499-500` has the same catch-all: any
/// `{io_request, From, ReplyAs, _Req}` with a pid From gets a reply.
pub(crate) fn try_decode_envelope(term: &Term) -> Option<IoEnvelope> {
    let els = match term {
        Term::Tuple(e) if e.len() == 4 => e,
        _ => return None,
    };
    if !matches!(&els[0], Term::Atom(a) if a.as_str() == "io_request") {
        return None;
    }
    let from = match &els[1] {
        Term::Pid(p) => p.clone(),
        // Non-pid From: not a valid io_request; ignore.
        _ => return None,
    };
    // OTP defines ReplyAs as an arbitrary term and echoes it unchanged in
    // `{io_reply, ReplyAs, Reply}` (`kernel/src/group.erl::io_reply/3`).
    let reply_as = els[2].clone();
    // Request body may be anything -- decode_request always returns a valid
    // IoRequest (falling back to IoRequest::Other for unrecognized shapes).
    // The caller will reply {error, request} for Other variants.
    let request = decode_request(&els[3]);
    Some(IoEnvelope {
        from,
        reply_as,
        request,
    })
}

fn decode_request(term: &Term) -> IoRequest {
    let els = match term {
        Term::Tuple(e) if !e.is_empty() => e,
        _ => return IoRequest::Other(term.clone()),
    };
    let tag = match &els[0] {
        Term::Atom(a) => a.as_str().to_owned(),
        _ => return IoRequest::Other(term.clone()),
    };
    match tag.as_str() {
        "put_chars" => decode_put_chars(els),
        "requests" => decode_requests(els),
        _ => IoRequest::Other(term.clone()),
    }
}

fn decode_put_chars(els: &[Term]) -> IoRequest {
    match els.len() {
        3 => match chardata_to_string(&els[2]) {
            Some(text) => IoRequest::PutChars {
                encoding: Some(els[1].clone()),
                text,
            },
            // Chardata decode failure: OTP replies
            // `{error, {put_chars, Enc, Chars}}`.
            // Reference: `group.erl:618-624`.
            None => IoRequest::PutCharsFailed {
                error_reason: Term::Tuple(vec![els[0].clone(), els[1].clone(), els[2].clone()]),
            },
        },
        // Backward-compat 2-tuple: `{put_chars, Binary}`.
        //
        // OTP sends this when `net_kernel:dflag_unicode_io/1` is false
        // (old-style node). The binary is encoded latin1 -- each byte
        // is a codepoint in the 0x00-0xFF range, NOT UTF-8.
        //
        // Reference: `stdlib/src/io.erl:1786-1789`.
        2 => match decode_bc_chardata(&els[1]) {
            Some(text) => IoRequest::PutChars {
                encoding: None,
                text,
            },
            None => IoRequest::Other(Term::Tuple(els.to_vec())),
        },
        // Backward-compat 4-tuple: `{put_chars, M, F, As}`.
        //
        // When `net_kernel:dflag_unicode_io/1` is false for the requesting
        // peer, OTP's `bc_req` in `io.erl:1744` strips the encoding field
        // from a 5-tuple `{put_chars, Enc, M, F, As}`, producing
        // `{put_chars, M, F, As}`. OTP's `group.erl:656-657` rewrites this
        // back to `{put_chars, latin1, M, F, As}` before dispatching.
        4 => {
            let latin1 = Term::Atom(Atom::from_utf8(b"latin1").expect("static atom"));
            // Synthesise the canonical 5-tuple [put_chars, latin1, M, F, As]
            // and delegate to the shared MFA path.
            let five = [
                els[0].clone(),
                latin1,
                els[1].clone(),
                els[2].clone(),
                els[3].clone(),
            ];
            decode_put_chars_mfa(&five)
        }
        5 => decode_put_chars_mfa(els),
        _ => IoRequest::Other(Term::Tuple(els.to_vec())),
    }
}

fn decode_put_chars_mfa(els: &[Term]) -> IoRequest {
    let Term::Atom(module) = &els[2] else {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    };
    let Term::Atom(function) = &els[3] else {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    };
    if module.as_str() != "io_lib" {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    }

    let args = match collect_proper_list(&els[4]) {
        Some(args) => args,
        None => return IoRequest::Other(Term::Tuple(els.to_vec())),
    };

    let text = match function.as_str() {
        // `{put_chars, Enc, io_lib, format|fwrite, [Fmt, Args]}` -- render via
        // the full erly_io_lib control-sequence interpreter.
        "format" | "fwrite" if args.len() == 2 => match format_io_text(&args[0], &args[1]) {
            // MFA render failure: OTP replies `{error, F}` (the function
            // atom). Reference: `group.erl:637`.
            Some(text) => text,
            None => {
                return IoRequest::PutCharsFailed {
                    error_reason: Term::Atom(function.clone()),
                };
            }
        },
        // `{put_chars, Enc, io_lib, write, [Term]}` -- rendered via
        // io_lib:write; io_lib:write always succeeds (no failure path).
        "write" if args.len() == 1 => erly_io_lib::write(&args[0]),
        _ => return IoRequest::Other(Term::Tuple(els.to_vec())),
    };

    IoRequest::PutChars {
        encoding: Some(els[1].clone()),
        text,
    }
}

/// Render `io_lib:format(Fmt, Args)` via [`erly_io_lib::format`].
///
/// `format` is OTP chardata (charlist or binary); `args` is a proper list of
/// term arguments passed straight through to the interpreter. Returns `None`
/// if the format is not decodable chardata, the args are not a proper list,
/// or the render fails (arg-count / type mismatch) -- the caller then surfaces
/// the request as [`IoRequest::Other`].
fn format_io_text(format: &Term, args: &Term) -> Option<String> {
    let format = chardata_to_string(format)?;
    let args = collect_proper_list(args)?;
    erly_io_lib::format(&format, &args).ok()
}

fn decode_requests(els: &[Term]) -> IoRequest {
    if els.len() != 2 {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    }
    let Some(requests) = collect_proper_list(&els[1]) else {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    };
    IoRequest::Requests {
        requests: requests.into_iter().map(|t| decode_request(&t)).collect(),
    }
}

fn collect_proper_list(term: &Term) -> Option<Vec<Term>> {
    let mut result = Vec::new();
    let mut cur = term;
    loop {
        match cur {
            Term::Nil => return Some(result),
            Term::List { elements, tail } => {
                result.extend(elements.iter().cloned());
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Decode OTP chardata (deep iolist or binary) to a Rust `String`.
///
/// OTP's `unicode:characters_to_binary` accepts **deep iolists**: proper
/// lists whose elements may be integer codepoints, binaries (UTF-8), or
/// further nested iolists. This mirrors that contract for put_chars chardata
/// that arrives with an encoding qualifier (unicode or latin1).
///
/// The binary leaves are decoded as UTF-8, which is correct for the 3-element
/// `{put_chars, unicode, Chars}` path (and for the charlist case generally,
/// since codepoints > 0xFF are valid unicode chardata).
///
/// The 2-tuple backward-compat path uses [`decode_bc_chardata`] instead,
/// where binary leaves are latin1.
pub(crate) fn chardata_to_string(term: &Term) -> Option<String> {
    let mut buf = String::new();
    flatten_chardata(term, &mut buf)?;
    Some(buf)
}

/// Recursively flatten an OTP chardata term into `buf`.
///
/// Chardata leaves are:
/// - `Binary` -- UTF-8 encoded bytes.
/// - `SmallInteger` / `Integer` (non-negative) -- unicode codepoints.
/// - `Nil` -- empty (contributes nothing).
///
/// A chardata list may contain any mix of those leaf types and further
/// nested proper lists of chardata. An improper list tail or a list element
/// that is neither a codepoint, a binary, nor a nested list is a wire-shape
/// mismatch and returns `None`.
fn flatten_chardata(term: &Term, buf: &mut String) -> Option<()> {
    match term {
        Term::Nil => {}
        Term::Binary(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            buf.push_str(s);
        }
        Term::SmallInteger(n) => {
            let c = char::from_u32(u32::from(*n))?;
            buf.push(c);
        }
        Term::Integer(n) if *n >= 0 => {
            let c = char::from_u32(*n as u32)?;
            buf.push(c);
        }
        Term::List { elements, tail } => {
            // Proper list only: a non-Nil tail is a malformed chardata shape.
            if !matches!(**tail, Term::Nil) {
                return None;
            }
            for e in elements {
                flatten_chardata(e, buf)?;
            }
        }
        _ => return None,
    }
    Some(())
}

/// Decode the backward-compat 2-tuple `{put_chars, Chars}` chardata.
///
/// When `dflag_unicode_io` is false (old-style node), OTP encodes the
/// text into a `latin1` binary before sending it as `{put_chars, Binary}`.
/// Each byte in that binary is a latin1 codepoint (0x00-0xFF), not UTF-8.
///
/// For a charlist in this position (OTP falls back to the original list
/// when `characters_to_binary` would fail; `stdlib/src/io.erl:1790-1794`),
/// treat it the same way: integer elements are latin1 codepoints, so any
/// byte value 0-255 is valid.
///
/// Reference: `stdlib/src/io.erl:1786-1795`.
fn decode_bc_chardata(term: &Term) -> Option<String> {
    match term {
        Term::Binary(bytes) => {
            // Each byte is a latin1 codepoint; all are valid Unicode
            // scalar values (U+0000-U+00FF).
            Some(bytes.iter().map(|&b| b as char).collect())
        }
        Term::Nil => Some(String::new()),
        Term::List { .. } => {
            // Charlist in the bc path: flatten with latin1 semantics.
            let mut buf = String::new();
            flatten_bc_chardata(term, &mut buf)?;
            Some(buf)
        }
        _ => None,
    }
}

/// Flatten a charlist with latin1 codepoint semantics.
///
/// Used for the 2-tuple `{put_chars, Chars}` path where integer elements
/// are latin1 bytes (0-255), not arbitrary Unicode codepoints.
fn flatten_bc_chardata(term: &Term, buf: &mut String) -> Option<()> {
    match term {
        Term::Nil => {}
        Term::Binary(bytes) => {
            buf.extend(bytes.iter().map(|&b| b as char));
        }
        // SmallInteger is u8 (0-255), always a valid latin1 codepoint.
        Term::SmallInteger(n) => {
            buf.push(*n as char);
        }
        Term::Integer(n) if *n >= 0 && *n <= 255 => {
            buf.push(*n as u8 as char);
        }
        Term::List { elements, tail } => {
            if !matches!(**tail, Term::Nil) {
                return None;
            }
            for e in elements {
                flatten_bc_chardata(e, buf)?;
            }
        }
        _ => return None,
    }
    Some(())
}
