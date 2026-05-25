//! io_protocol request decoder.
//!
//! The OTP io_protocol sends `{io_request, FromPid, MRef, Request}` to the
//! group-leader pid. This module decodes the outer envelope and the `Request`
//! field into typed Rust values.
//!
//! Reference: `stdlib/src/io.erl:1668` (sender side) and
//! `kernel/src/group.erl` (receiver side).

use rizer_etf::Term;
use rizer_symbols::{Pid, Ref};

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
    /// `{put_chars, Encoding, Chars}` or `{put_chars, Chars}`.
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
            let text = charlist_or_binary_to_string(&els[2]);
            IoRequest::PutChars { encoding, text }
        }
        2 => {
            let text = charlist_or_binary_to_string(&els[1]);
            IoRequest::PutChars {
                encoding: None,
                text,
            }
        }
        _ => IoRequest::Other(Term::Tuple(els.to_vec())),
    }
}

/// Decode `{requests, [Request, ...]}`.
///
/// Reference: `io.erl:1695-1731` (`io_requests`).
fn decode_requests(els: &[Term]) -> IoRequest {
    if els.len() != 2 {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    }
    let requests = collect_list(&els[1])
        .into_iter()
        .map(|t| decode_request(&t))
        .collect();
    IoRequest::Requests { requests }
}

/// Convert a Term list to a Vec<Term> (stops at non-list tail).
fn collect_list(term: &Term) -> Vec<Term> {
    let mut result = Vec::new();
    let mut cur = term;
    loop {
        match cur {
            Term::Nil => break,
            Term::List { elements, tail } => {
                result.extend(elements.iter().cloned());
                cur = tail;
            }
            _ => break,
        }
    }
    result
}

/// Convert a charlist or binary to a Rust `String`, best-effort.
///
/// OTP's `put_chars` sends either:
/// - A charlist: a list of codepoint integers (unicode encoding).
/// - A binary: raw bytes (latin1 or utf-8).
///
/// Unknown shapes produce an empty string and are silently dropped; the host
/// replies `ok` regardless (the io_protocol has no error-per-char path).
fn charlist_or_binary_to_string(term: &Term) -> String {
    match term {
        Term::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Term::Nil => String::new(),
        Term::List { .. } => {
            let items = collect_list(term);
            let mut s = String::with_capacity(items.len());
            for item in &items {
                let cp = match item {
                    Term::SmallInteger(n) => *n as u32,
                    Term::Integer(n) => {
                        if *n >= 0 {
                            *n as u32
                        } else {
                            0xFFFD
                        }
                    }
                    _ => 0xFFFD,
                };
                if let Some(c) = char::from_u32(cp) {
                    s.push(c);
                } else {
                    s.push('\u{FFFD}');
                }
            }
            s
        }
        _ => String::new(),
    }
}
