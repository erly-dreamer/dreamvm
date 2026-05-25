//! io_protocol request decoder (shared with rizer-io-host-blocking).
//!
//! This is a copy of the blocking-sibling's protocol decoder. Both crates
//! perform identical ETF decoding against the same OTP wire shapes; sharing
//! via a `-core` crate is not warranted (only two users, no divergence risk).
//!
//! Reference: `stdlib/src/io.erl:1668` and `kernel/src/group.erl`.

use rizer_etf::Term;
use rizer_symbols::{Pid, Ref};

/// A decoded io_protocol request.
///
/// Each variant corresponds to one OTP io request shape that this host
/// handles. Unrecognised shapes are surfaced as [`IoRequest::Other`].
///
/// # OTP references
///
/// - `{put_chars, Encoding, Chars}`: `io.erl:175-179`, `group.erl:240-244`
/// - `{requests, RequestList}`: `io.erl:1695-1731` (batch)
#[derive(Debug, Clone)]
pub enum IoRequest {
    /// `{put_chars, Encoding, Chars}` or `{put_chars, Chars}`.
    ///
    /// The most common io request; produced by `io:format/2`, `io:write/2`,
    /// `io:put_chars/2`, and `io:nl/1`.
    PutChars {
        /// Encoding atom (e.g. `unicode`, `latin1`), or `None` for legacy form.
        encoding: Option<Term>,
        /// The text, decoded from the OTP charlist or binary.
        text: String,
    },
    /// `{requests, [Request]}` -- a batch of io requests.
    Requests {
        /// The sub-requests (recursively decoded).
        requests: Vec<IoRequest>,
    },
    /// An io request shape not recognised by this v0.1 decoder.
    Other(Term),
}

/// Decoded outer io_protocol envelope.
pub(crate) struct IoEnvelope {
    pub from: Pid,
    pub mref: Ref,
    pub request: IoRequest,
}

/// Try to decode a raw `Term` as an `{io_request, From, MRef, Request}` envelope.
///
/// Returns `None` if the term does not match the outer io_request shape.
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
        3 => IoRequest::PutChars {
            encoding: Some(els[1].clone()),
            text: charlist_or_binary_to_string(&els[2]),
        },
        2 => IoRequest::PutChars {
            encoding: None,
            text: charlist_or_binary_to_string(&els[1]),
        },
        _ => IoRequest::Other(Term::Tuple(els.to_vec())),
    }
}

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

pub(crate) fn charlist_or_binary_to_string(term: &Term) -> String {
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
