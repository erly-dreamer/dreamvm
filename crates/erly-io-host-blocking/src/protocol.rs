//! io_protocol request decoder.
//!
//! The OTP io_protocol sends `{io_request, FromPid, MRef, Request}` to the
//! group-leader pid. This module decodes the outer envelope and the `Request`
//! field into typed Rust values.
//!
//! Reference: `stdlib/src/io.erl:1668` (sender side) and
//! `kernel/src/group.erl` (receiver side).

use erly_etf::{Term, decode_string};
use erly_symbols::{Pid, Ref};

/// A decoded io_protocol request.
///
/// Each variant corresponds to one OTP io request shape that this host
/// handles. Unrecognised shapes are surfaced as [`IoRequest::Other`] so the
/// consumer can observe them.
///
/// # OTP references
///
/// - `{put_chars, Encoding, Chars}`: `io.erl:175-179`, `group.erl:240-244`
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
    /// `encoding` is typically the atom `unicode` or `latin1`.
    PutChars {
        /// Encoding atom (e.g. `unicode`, `latin1`).
        encoding: Option<Term>,
        /// The text to write, decoded from the OTP charlist or binary.
        text: String,
    },
    /// `{requests, [Request]}` -- a batch of io requests.
    ///
    /// The host processes each sub-request in order and replies once to the
    /// batch. The consumer receives one `Requests` event; individual
    /// sub-requests are available via the `requests` field.
    Requests {
        /// The sub-requests (recursively decoded).
        requests: Vec<IoRequest>,
    },
    /// An io request shape not recognised by this v0.1 decoder.
    ///
    /// The raw OTP term is preserved for consumer inspection.
    Other(Term),
}

impl IoRequest {
    pub(crate) fn is_supported(&self) -> bool {
        match self {
            IoRequest::PutChars { .. } => true,
            IoRequest::Requests { requests } => requests.iter().all(IoRequest::is_supported),
            IoRequest::Other(_) => false,
        }
    }
}

/// Decoded outer io_protocol envelope.
pub(crate) struct IoEnvelope {
    /// The pid that sent the io_request (should receive the io_reply).
    pub from: Pid,
    /// The monitor reference used as the reply tag.
    pub mref: Ref,
    /// The decoded request.
    pub request: IoRequest,
}

/// Try to decode a raw `Term` as an `{io_request, From, MRef, Request}` envelope.
///
/// Returns `None` if the term does not match the outer io_request shape.
///
/// Reference: `stdlib/src/io.erl:1668` -- the sender encodes
/// `{io_request, self(), Mref, Converted}`.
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
        _ => return None,
    };
    let mref = match &els[2] {
        Term::Reference(r) => r.clone(),
        _ => return None,
    };
    let request = decode_request(&els[3]);
    Some(IoEnvelope {
        from,
        mref,
        request,
    })
}

/// Decode an io request term into a typed [`IoRequest`].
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

/// Decode `{put_chars, Encoding, Chars}` or `{put_chars, Chars}`.
///
/// OTP emits two shapes:
/// - 3-tuple: `{put_chars, unicode, Chars}` (modern)
/// - 2-tuple: `{put_chars, Chars}` (legacy/pre-unicode)
///
/// Reference: `io.erl:172-179`.
fn decode_put_chars(els: &[Term]) -> IoRequest {
    match els.len() {
        3 => {
            let encoding = Some(els[1].clone());
            match charlist_or_binary_to_string(&els[2]) {
                Some(text) => IoRequest::PutChars { encoding, text },
                None => IoRequest::Other(Term::Tuple(els.to_vec())),
            }
        }
        2 => match charlist_or_binary_to_string(&els[1]) {
            Some(text) => IoRequest::PutChars {
                encoding: None,
                text,
            },
            None => IoRequest::Other(Term::Tuple(els.to_vec())),
        },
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
            Some(text) => text,
            None => return IoRequest::Other(Term::Tuple(els.to_vec())),
        },
        // `{put_chars, Enc, io_lib, write, [Term]}` -- render via io_lib:write.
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
    let format = charlist_or_binary_to_string(format)?;
    let args = collect_proper_list(args)?;
    erly_io_lib::format(&format, &args).ok()
}

/// Decode `{requests, [Request, ...]}`.
///
/// Reference: `io.erl:1695-1731` (`io_requests`).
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

/// OTP's `put_chars` sends either:
/// - A charlist: a list of codepoint integers (unicode encoding).
/// - A binary: raw bytes (latin1 or utf-8).
fn charlist_or_binary_to_string(term: &Term) -> Option<String> {
    match term {
        Term::Binary(_) | Term::Nil | Term::List { .. } => decode_string(term).ok(),
        _ => None,
    }
}
