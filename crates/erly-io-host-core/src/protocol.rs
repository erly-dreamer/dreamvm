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
        /// The decoded leaf requests in wire order. Nested `requests` wrappers
        /// are flattened during decode.
        requests: Vec<IoRequest>,
    },
    /// An io request shape this decoder does not recognise.
    ///
    /// The raw OTP term is preserved for caller inspection. The host
    /// replies `{error, request}` for these.
    Other(Term),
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
        Term::Atom(a) => a.as_str(),
        _ => return IoRequest::Other(term.clone()),
    };
    match tag {
        "put_chars" => decode_put_chars(els),
        "requests" => decode_requests(els),
        _ => IoRequest::Other(term.clone()),
    }
}

fn decode_put_chars(els: &[Term]) -> IoRequest {
    match els.len() {
        3 => {
            let Some(encoding) = chardata_encoding(&els[1]) else {
                return IoRequest::Other(Term::Tuple(els.to_vec()));
            };
            match chardata_to_string(&els[2], encoding) {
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
            }
        }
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
    let Some(encoding) = chardata_encoding(&els[1]) else {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    };

    let args = match collect_proper_list(&els[4]) {
        Some(args) => args,
        None => return IoRequest::Other(Term::Tuple(els.to_vec())),
    };

    let text = match function.as_str() {
        // `{put_chars, Enc, io_lib, format|fwrite, [Fmt, Args]}` -- render via
        // the full erly_io_lib control-sequence interpreter.
        "format" | "fwrite" if args.len() == 2 => {
            match format_io_text(&args[0], &args[1], encoding) {
                // MFA render failure: OTP replies `{error, F}` (the function
                // atom). Reference: `group.erl:637`.
                Some(text) => text,
                None => {
                    return IoRequest::PutCharsFailed {
                        error_reason: Term::Atom(function.clone()),
                    };
                }
            }
        }
        // `{put_chars, Enc, io_lib, write, [Term]}` -- rendered via
        // io_lib:write; io_lib:write always succeeds (no failure path).
        "write" if args.len() == 1 => erly_etf::io_lib::write(&args[0]),
        _ => return IoRequest::Other(Term::Tuple(els.to_vec())),
    };

    IoRequest::PutChars {
        encoding: Some(els[1].clone()),
        text,
    }
}

/// Render `io_lib:format(Fmt, Args)` via [`erly_etf::io_lib::format_chardata`].
///
/// `format` is OTP chardata (charlist or binary); `args` is a proper list of
/// term arguments passed straight through to the interpreter. Returns `None`
/// if the format is not decodable chardata, the args are not a proper list,
/// or the render fails (arg-count / type mismatch) -- the caller then surfaces
/// [`IoRequest::PutCharsFailed`] with the function atom as its error reason.
fn format_io_text(format: &Term, args: &Term, encoding: ChardataEncoding) -> Option<String> {
    let args = collect_proper_list(args)?;
    let (format, args) = scan_format_term(format, &args, encoding)?;
    let rendered = erly_etf::io_lib::format_chardata(&format, &args).ok()?;
    // `io_lib:format/2` may legally return non-scalar integers from `~tc`.
    // OTP's group server validates the returned chardata only when it crosses
    // the unicode device boundary (`group.erl::putc_request/3`). Keep that
    // split: preserve first, reject here, and reply `{error, format}`.
    chardata_to_string(&rendered, encoding)
}

/// Convert the `io_lib:format/2` format term using `io_lib_format:scan/2`
/// input rules.
///
/// A top-level atom is scanned as `atom_to_list`, and a top-level binary as
/// `binary_to_list`; neither depends on the output request encoding. A proper
/// list is scanned element by element. Integer elements are format syntax;
/// nested terms are opaque literals except in the second-dot pad slot, where
/// OTP accepts the term itself. The scanner rewrites such a pad to `*` and
/// weaves the term into the argument stream at that exact control position.
enum FormatToken {
    Character(char),
    Integer(Term),
    Literal(Term),
}

impl FormatToken {
    fn character(&self) -> Option<char> {
        match self {
            FormatToken::Character(character) => Some(*character),
            FormatToken::Integer(term) => integer_codepoint(term).and_then(char::from_u32),
            FormatToken::Literal(_) => None,
        }
    }

    fn pad_term(&self) -> Option<&Term> {
        match self {
            FormatToken::Character(_) => None,
            FormatToken::Integer(term) => Some(term),
            FormatToken::Literal(term) => Some(term),
        }
    }
}

fn scan_format_term(
    format: &Term,
    args: &[Term],
    output_encoding: ChardataEncoding,
) -> Option<(String, Vec<Term>)> {
    let tokens = match format {
        Term::Atom(atom) => atom.as_str().chars().map(FormatToken::Character).collect(),
        Term::Binary(bytes) => bytes
            .iter()
            .map(|byte| FormatToken::Character(*byte as char))
            .collect(),
        Term::Nil => Vec::new(),
        Term::List { .. } => collect_proper_list_refs(format)?
            .into_iter()
            .map(|element| {
                if matches!(
                    element,
                    Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
                ) {
                    Some(FormatToken::Integer(element.clone()))
                } else {
                    Some(FormatToken::Literal(element.clone()))
                }
            })
            .collect::<Option<Vec<_>>>()?,
        _ => return None,
    };

    let mut scanned = String::new();
    let mut woven_args = Vec::new();
    let mut token_index = 0;
    let mut arg_index = 0;
    while token_index < tokens.len() {
        if let Some(character) = tokens[token_index].character() {
            if character == '~' {
                scanned.push('~');
                token_index += 1;
                scan_control_tokens(
                    &tokens,
                    &mut token_index,
                    args,
                    &mut arg_index,
                    &mut woven_args,
                    &mut scanned,
                )?;
            } else {
                scanned.push(character);
                token_index += 1;
            }
        } else {
            match &tokens[token_index] {
                FormatToken::Literal(literal) => {
                    // OTP calls string:length on each top-level non-integer
                    // scan item independently. A binary item must therefore
                    // be complete UTF-8 by itself. A nested list remains one
                    // opaque chardata item and reaches the output device under
                    // that request's encoding.
                    let text = match literal {
                        Term::Binary(bytes) => {
                            let utf8 = std::str::from_utf8(bytes).ok()?;
                            match output_encoding {
                                ChardataEncoding::Unicode => utf8.to_owned(),
                                ChardataEncoding::Latin1 => {
                                    bytes.iter().map(|byte| *byte as char).collect()
                                }
                            }
                        }
                        Term::Nil | Term::List { .. } => {
                            chardata_to_string(literal, output_encoding)?
                        }
                        _ => return None,
                    };
                    for character in text.chars() {
                        scanned.push(character);
                        if character == '~' {
                            scanned.push('~');
                        }
                    }
                    token_index += 1;
                }
                FormatToken::Integer(_) => return None,
                FormatToken::Character(_) => unreachable!("character handled above"),
            }
        }
    }
    woven_args.extend(args[arg_index..].iter().cloned());
    Some((scanned, woven_args))
}

fn scan_control_tokens(
    tokens: &[FormatToken],
    token_index: &mut usize,
    args: &[Term],
    arg_index: &mut usize,
    woven_args: &mut Vec<Term>,
    scanned: &mut String,
) -> Option<()> {
    if copy_token_character(tokens, token_index, scanned, '-') {
        // optional left-adjust marker
    }
    copy_field_value(tokens, token_index, args, arg_index, woven_args, scanned)?;

    if copy_token_character(tokens, token_index, scanned, '.') {
        copy_field_value(tokens, token_index, args, arg_index, woven_args, scanned)?;
    }
    if copy_token_character(tokens, token_index, scanned, '.') {
        match tokens.get(*token_index)? {
            token if token.character() == Some('*') => {
                scanned.push('*');
                *token_index += 1;
                weave_original_arg(args, arg_index, woven_args)?;
            }
            token if token.character().is_some() => {
                scanned.push(token.character().expect("checked"));
                *token_index += 1;
            }
            token => {
                scanned.push('*');
                woven_args.push(token.pad_term()?.clone());
                *token_index += 1;
            }
        }
    }
    while let Some(character @ ('t' | 'l' | 'k')) =
        tokens.get(*token_index).and_then(FormatToken::character)
    {
        scanned.push(character);
        *token_index += 1;
    }
    let control = tokens.get(*token_index)?.character()?;
    scanned.push(control);
    *token_index += 1;
    let arity = match control {
        '~' | 'n' => 0,
        'W' | 'P' | 'x' | 'X' => 2,
        'i' | 'c' | 's' | 'w' | 'p' | 'e' | 'f' | 'g' | 'b' | 'B' | '+' | '#' => 1,
        _ => 0,
    };
    for _ in 0..arity {
        weave_original_arg(args, arg_index, woven_args)?;
    }
    Some(())
}

fn copy_token_character(
    tokens: &[FormatToken],
    token_index: &mut usize,
    scanned: &mut String,
    expected: char,
) -> bool {
    if tokens.get(*token_index).and_then(FormatToken::character) == Some(expected) {
        scanned.push(expected);
        *token_index += 1;
        true
    } else {
        false
    }
}

fn copy_field_value(
    tokens: &[FormatToken],
    token_index: &mut usize,
    args: &[Term],
    arg_index: &mut usize,
    woven_args: &mut Vec<Term>,
    scanned: &mut String,
) -> Option<()> {
    if copy_token_character(tokens, token_index, scanned, '*') {
        weave_original_arg(args, arg_index, woven_args)?;
        return Some(());
    }
    while let Some(character) = tokens.get(*token_index).and_then(FormatToken::character) {
        if !character.is_ascii_digit() {
            break;
        }
        scanned.push(character);
        *token_index += 1;
    }
    Some(())
}

fn weave_original_arg(
    args: &[Term],
    arg_index: &mut usize,
    woven_args: &mut Vec<Term>,
) -> Option<()> {
    woven_args.push(args.get(*arg_index)?.clone());
    *arg_index += 1;
    Some(())
}

fn decode_requests(els: &[Term]) -> IoRequest {
    if els.len() != 2 {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    }
    let Some(requests) = collect_proper_list_refs(&els[1]) else {
        return IoRequest::Other(Term::Tuple(els.to_vec()));
    };
    let mut pending = requests.into_iter().rev().collect::<Vec<_>>();
    let mut flattened = Vec::new();
    while let Some(request) = pending.pop() {
        if let Term::Tuple(parts) = request
            && parts.len() == 2
            && matches!(&parts[0], Term::Atom(tag) if tag.as_str() == "requests")
            && let Some(nested) = collect_proper_list_refs(&parts[1])
        {
            pending.extend(nested.into_iter().rev());
        } else {
            flattened.push(decode_request(request));
        }
    }
    IoRequest::Requests {
        requests: flattened,
    }
}

fn collect_proper_list_refs(term: &Term) -> Option<Vec<&Term>> {
    let mut result = Vec::new();
    let mut cur = term;
    loop {
        match cur {
            Term::Nil => return Some(result),
            Term::List { elements, tail } => {
                result.extend(elements);
                cur = tail;
            }
            _ => return None,
        }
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

#[derive(Clone, Copy)]
enum ChardataEncoding {
    Unicode,
    Latin1,
}

fn chardata_encoding(term: &Term) -> Option<ChardataEncoding> {
    let Term::Atom(encoding) = term else {
        return None;
    };
    match encoding.as_str() {
        "unicode" => Some(ChardataEncoding::Unicode),
        "latin1" => Some(ChardataEncoding::Latin1),
        _ => None,
    }
}

/// Decode OTP chardata (deep iolist or binary) to a Rust `String`.
///
/// OTP's `unicode:characters_to_binary` accepts **deep iolists** whose
/// elements may be integer codepoints, binaries, or further nested iolists.
/// The outer list may have a final binary improper tail. This mirrors that
/// contract for put_chars chardata carrying a `unicode` or `latin1` qualifier.
///
/// Binary leaves follow the request encoding: UTF-8 for `unicode`, one
/// codepoint per byte for `latin1`. A final binary is a valid improper-list
/// tail (`[65 | <<66>>]`); any other improper tail is rejected.
fn chardata_to_string(term: &Term, encoding: ChardataEncoding) -> Option<String> {
    if !matches!(term, Term::Nil | Term::Binary(_) | Term::List { .. }) {
        return None;
    }
    let mut buf = String::new();
    flatten_chardata(term, encoding, &mut buf)?;
    Some(buf)
}

/// Iteratively flatten an OTP chardata term into `buf`.
///
/// Chardata leaves are:
/// - `Binary` -- UTF-8 encoded bytes.
/// - `SmallInteger` / `Integer` / `BigInt` (non-negative) -- codepoints.
/// - `Nil` -- empty (contributes nothing).
///
/// The cursor stack grows with nesting depth, not list width, and no
/// user-controlled nesting reaches the native call stack.
fn flatten_chardata(term: &Term, encoding: ChardataEncoding, buf: &mut String) -> Option<()> {
    struct ListFrame<'a> {
        elements: &'a [Term],
        next: usize,
        tail: &'a Term,
    }

    let mut frames = Vec::<ListFrame<'_>>::new();
    let mut current = Some(term);
    // Adjacent binary leaves form one byte stream for unicode conversion.
    // Retain only an incomplete UTF-8 suffix across list/nesting boundaries.
    let mut pending_utf8 = Vec::new();

    loop {
        if let Some(item) = current.take() {
            match item {
                Term::Nil => {}
                Term::Binary(bytes) => append_binary(bytes, encoding, buf, &mut pending_utf8)?,
                Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => {
                    finish_binary_segment(encoding, &pending_utf8)?;
                    let codepoint = integer_codepoint(item)?;
                    match encoding {
                        ChardataEncoding::Unicode => buf.push(char::from_u32(codepoint)?),
                        ChardataEncoding::Latin1 if codepoint <= 0xFF => {
                            buf.push(codepoint as u8 as char)
                        }
                        ChardataEncoding::Latin1 => return None,
                    }
                }
                Term::List { elements, tail } => {
                    if let Some(first) = elements.first() {
                        frames.push(ListFrame {
                            elements,
                            next: 1,
                            tail,
                        });
                        current = Some(first);
                        continue;
                    }
                    match tail.as_ref() {
                        Term::Nil => {}
                        tail @ (Term::Binary(_) | Term::List { .. }) => {
                            current = Some(tail);
                            continue;
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }

        loop {
            let Some(frame) = frames.last_mut() else {
                finish_binary_segment(encoding, &pending_utf8)?;
                return Some(());
            };
            if frame.next < frame.elements.len() {
                current = Some(&frame.elements[frame.next]);
                frame.next += 1;
                break;
            }
            let tail = frame.tail;
            frames.pop();
            match tail {
                Term::Nil => {}
                tail @ (Term::Binary(_) | Term::List { .. }) => {
                    current = Some(tail);
                    break;
                }
                _ => return None,
            }
        }
    }
}

fn append_binary(
    bytes: &[u8],
    encoding: ChardataEncoding,
    buf: &mut String,
    pending_utf8: &mut Vec<u8>,
) -> Option<()> {
    match encoding {
        ChardataEncoding::Unicode => append_utf8_chunk(bytes, buf, pending_utf8)?,
        ChardataEncoding::Latin1 => buf.extend(bytes.iter().map(|byte| *byte as char)),
    }
    Some(())
}

fn append_utf8_chunk(bytes: &[u8], buf: &mut String, pending_utf8: &mut Vec<u8>) -> Option<()> {
    let mut remaining = bytes;
    if !pending_utf8.is_empty() {
        let sequence_len = utf8_sequence_len(pending_utf8[0])?;
        let needed = sequence_len.checked_sub(pending_utf8.len())?;
        let taken = needed.min(remaining.len());
        pending_utf8.extend_from_slice(&remaining[..taken]);
        remaining = &remaining[taken..];
        if pending_utf8.len() < sequence_len {
            return Some(());
        }
        buf.push_str(std::str::from_utf8(pending_utf8).ok()?);
        pending_utf8.clear();
    }

    if remaining.is_empty() {
        return Some(());
    }
    match std::str::from_utf8(remaining) {
        Ok(text) => buf.push_str(text),
        Err(error) => {
            let valid_up_to = error.valid_up_to();
            buf.push_str(
                std::str::from_utf8(&remaining[..valid_up_to])
                    .expect("from_utf8 valid_up_to is a UTF-8 boundary"),
            );
            if error.error_len().is_some() {
                return None;
            }
            pending_utf8.extend_from_slice(&remaining[valid_up_to..]);
        }
    }
    Some(())
}

fn utf8_sequence_len(first: u8) -> Option<usize> {
    match first {
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

fn finish_binary_segment(encoding: ChardataEncoding, pending_utf8: &[u8]) -> Option<()> {
    match encoding {
        ChardataEncoding::Unicode if !pending_utf8.is_empty() => None,
        ChardataEncoding::Unicode | ChardataEncoding::Latin1 => Some(()),
    }
}

fn integer_codepoint(term: &Term) -> Option<u32> {
    match term {
        Term::SmallInteger(value) => Some(u32::from(*value)),
        Term::Integer(value) => u32::try_from(*value).ok(),
        Term::BigInt(value) => {
            let significant = value
                .digits
                .iter()
                .rposition(|digit| *digit != 0)
                .map_or(&[][..], |last| &value.digits[..=last]);
            if significant.is_empty() {
                return Some(0);
            }
            if value.sign == erly_etf::Sign::Negative {
                return None;
            }
            let mut codepoint = 0_u32;
            if significant.len() > 4 {
                return None;
            }
            for (index, digit) in significant.iter().copied().enumerate() {
                codepoint |= u32::from(digit) << (index * 8);
            }
            Some(codepoint)
        }
        _ => None,
    }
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
    chardata_to_string(term, ChardataEncoding::Latin1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &str) -> Term {
        Term::Atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
    }

    fn list(elements: Vec<Term>) -> Term {
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    fn format_request(format: &str, args: Vec<Term>) -> Term {
        format_term_request("unicode", Term::Binary(format.as_bytes().to_vec()), args)
    }

    fn format_term_request(encoding: &str, format: Term, args: Vec<Term>) -> Term {
        Term::Tuple(vec![
            atom("put_chars"),
            atom(encoding),
            atom("io_lib"),
            atom("format"),
            list(vec![format, list(args)]),
        ])
    }

    fn put_chars_request(encoding: &str, chars: Term) -> Term {
        Term::Tuple(vec![atom("put_chars"), atom(encoding), chars])
    }

    fn requests_request(requests: Vec<Term>) -> Term {
        Term::Tuple(vec![atom("requests"), list(requests)])
    }

    fn pow2_bigint(bit: usize) -> Term {
        let mut digits = vec![0; bit / 8 + 1];
        digits[bit / 8] = 1 << (bit % 8);
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits,
        })
    }

    #[test]
    fn unicode_tc_is_validated_after_io_lib_rendering() {
        for invalid in [-1, 0xD800, 0x110000] {
            let request = format_request("~tc", vec![Term::Integer(invalid)]);
            match decode_request(&request) {
                IoRequest::PutCharsFailed {
                    error_reason: Term::Atom(ref reason),
                } => assert_eq!(reason.as_str(), "format"),
                other => panic!("invalid scalar {invalid} must fail the device: {other:?}"),
            }
        }
        let huge = pow2_bigint(100);
        let request = format_request("~tc", vec![huge]);
        assert!(
            matches!(decode_request(&request), IoRequest::PutCharsFailed { .. }),
            "an arbitrary-precision ~tc integer must survive io_lib and fail at the device"
        );

        let request = format_request(
            "A~tc~tc~tc~tcZ",
            vec![
                Term::SmallInteger(0),
                Term::Integer(0xD7FF),
                Term::Integer(0xE000),
                Term::Integer(0x10FFFF),
            ],
        );
        match decode_request(&request) {
            IoRequest::PutChars { text, .. } => {
                assert_eq!(text, "A\0\u{D7FF}\u{E000}\u{10FFFF}Z")
            }
            other => panic!("valid scalar boundaries must reach the sink: {other:?}"),
        }
    }

    #[test]
    fn ignored_format_fields_accept_arbitrary_integer_metadata() {
        let positive = pow2_bigint(100);
        let negative = match &positive {
            Term::BigInt(value) => Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Negative,
                digits: value.digits.clone(),
            }),
            _ => unreachable!("helper returns bigint"),
        };
        for huge in [positive, negative] {
            for (format, args, expected) in [
                ("~*i", vec![huge.clone(), Term::Integer(42)], ""),
                ("~-*i", vec![huge.clone(), Term::Integer(42)], ""),
                ("~.*i", vec![huge.clone(), Term::Integer(42)], ""),
                ("~.*n", vec![huge.clone()], "\n"),
            ] {
                match decode_request(&format_request(format, args)) {
                    IoRequest::PutChars { text, .. } => assert_eq!(text, expected),
                    other => panic!("ignored integer metadata must reach the sink: {other:?}"),
                }
            }
        }
        match decode_request(&format_request(
            "~*i",
            vec![Term::Integer(i32::MIN), Term::Integer(42)],
        )) {
            IoRequest::PutChars { text, .. } => assert!(text.is_empty()),
            other => panic!("i32::MIN ignored width must reach the sink: {other:?}"),
        }
        assert!(matches!(
            decode_request(&format_request("~.*n", vec![atom("not_integer")],)),
            IoRequest::PutCharsFailed { .. }
        ));
    }

    #[test]
    fn format_terms_follow_io_lib_scan_rules_before_output_encoding() {
        for encoding in ["unicode", "latin1"] {
            match decode_request(&format_term_request(encoding, atom("foo"), Vec::new())) {
                IoRequest::PutChars { text, .. } => assert_eq!(text, "foo"),
                other => panic!("atom format must scan as atom_to_list: {other:?}"),
            }
        }
        for encoding in ["unicode", "latin1"] {
            match decode_request(&format_term_request(
                encoding,
                Term::Binary(vec![0xC3, 0xA9]),
                Vec::new(),
            )) {
                IoRequest::PutChars { text, .. } => assert_eq!(text, "Ã©"),
                other => panic!("top-level binary scans through binary_to_list: {other:?}"),
            }
        }
        for (encoding, expected) in [("unicode", "é"), ("latin1", "Ã©")] {
            match decode_request(&format_term_request(
                encoding,
                list(vec![Term::Binary(vec![0xC3, 0xA9])]),
                Vec::new(),
            )) {
                IoRequest::PutChars { text, .. } => assert_eq!(text, expected),
                other => panic!("binary scan item must retain its byte payload: {other:?}"),
            }
        }

        match decode_request(&format_term_request(
            "unicode",
            list(vec![Term::Binary(b"~w".to_vec())]),
            Vec::new(),
        )) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "~w"),
            other => panic!("nested format terms are literal, not controls: {other:?}"),
        }
        match decode_request(&format_term_request(
            "unicode",
            Term::Binary(b"~w".to_vec()),
            vec![Term::Integer(42)],
        )) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "42"),
            other => panic!("top-level binary bytes remain format syntax: {other:?}"),
        }

        for broken_control in [
            list(vec![Term::SmallInteger(b'~'), Term::Binary(b"w".to_vec())]),
            list(vec![
                Term::SmallInteger(b'~'),
                list(vec![Term::SmallInteger(b'w')]),
            ]),
            list(vec![
                Term::SmallInteger(b'~'),
                Term::Binary(b"5".to_vec()),
                Term::SmallInteger(b'w'),
            ]),
        ] {
            assert!(matches!(
                decode_request(&format_term_request(
                    "unicode",
                    broken_control,
                    vec![Term::Integer(42)],
                )),
                IoRequest::PutCharsFailed {
                    error_reason: Term::Atom(ref reason)
                } if reason.as_str() == "format"
            ));
        }

        let literal_binary_pad = list(vec![
            Term::SmallInteger(b'~'),
            Term::SmallInteger(b'5'),
            Term::SmallInteger(b'.'),
            Term::SmallInteger(b'.'),
            Term::Binary(b"xy".to_vec()),
            Term::SmallInteger(b'w'),
        ]);
        match decode_request(&format_term_request(
            "unicode",
            literal_binary_pad,
            vec![Term::Integer(42)],
        )) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "xyxyxy42"),
            other => panic!("nested binary is valid in the pad slot: {other:?}"),
        }
        for unused_pad in [
            Term::Atom(Atom::known("foo")),
            Term::Integer(0x110000),
            Term::Integer(-1),
            Term::Integer(0xD800),
        ] {
            let format = list(vec![
                Term::SmallInteger(b'~'),
                Term::SmallInteger(b'.'),
                Term::SmallInteger(b'.'),
                unused_pad,
                Term::SmallInteger(b'w'),
            ]);
            match decode_request(&format_term_request(
                "unicode",
                format,
                vec![Term::Integer(42)],
            )) {
                IoRequest::PutChars { text, .. } => assert_eq!(text, "42"),
                other => panic!("unused arbitrary pad term must be accepted: {other:?}"),
            }
        }

        for encoding in ["unicode", "latin1"] {
            for split_top_level in [
                list(vec![Term::Binary(vec![0xC3]), Term::Binary(vec![0xA9])]),
                list(vec![
                    Term::Binary(vec![0xE2]),
                    Term::Binary(vec![0x82, 0xAC]),
                ]),
                list(vec![Term::Binary(vec![0xFF])]),
            ] {
                assert!(matches!(
                    decode_request(&format_term_request(
                        encoding,
                        split_top_level,
                        Vec::new(),
                    )),
                    IoRequest::PutCharsFailed {
                        error_reason: Term::Atom(ref reason)
                    } if reason.as_str() == "format"
                ));
            }
        }

        let nested_split_euro = list(vec![list(vec![
            Term::Binary(vec![0xE2]),
            Term::Binary(vec![0x82, 0xAC]),
        ])]);
        match decode_request(&format_term_request(
            "unicode",
            nested_split_euro,
            Vec::new(),
        )) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "€"),
            other => panic!("one nested chardata item may stream UTF-8 leaves: {other:?}"),
        }
        let nested_ff = list(vec![list(vec![Term::Binary(vec![0xFF])])]);
        match decode_request(&format_term_request("latin1", nested_ff, Vec::new())) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "ÿ"),
            other => panic!("nested literal reaches the latin1 output device: {other:?}"),
        }

        let improper = Term::List {
            elements: vec![Term::SmallInteger(b'f')],
            tail: Box::new(Term::SmallInteger(b'o')),
        };
        for malformed in [improper, Term::Integer(42)] {
            assert!(matches!(
                decode_request(&format_term_request("unicode", malformed, Vec::new())),
                IoRequest::PutCharsFailed {
                    error_reason: Term::Atom(ref reason)
                } if reason.as_str() == "format"
            ));
        }
    }

    #[test]
    fn chardata_honours_encoding_and_improper_binary_tails() {
        let improper = Term::List {
            elements: vec![Term::SmallInteger(b'A')],
            tail: Box::new(Term::Binary(vec![b'B'])),
        };
        match decode_request(&put_chars_request("unicode", improper)) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "AB"),
            other => panic!("binary improper tail is valid chardata: {other:?}"),
        }

        match decode_request(&put_chars_request("latin1", Term::Binary(vec![0xFF]))) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "ÿ"),
            other => panic!("latin1 binary bytes must map one-for-one: {other:?}"),
        }
        assert!(
            matches!(
                decode_request(&put_chars_request("unicode", Term::Binary(vec![0xFF]))),
                IoRequest::PutCharsFailed { .. }
            ),
            "the same non-UTF-8 binary must fail under unicode"
        );

        let split_euro = list(vec![
            Term::Binary(vec![0xE2]),
            list(vec![Term::Nil, Term::Binary(vec![0x82])]),
            Term::Binary(vec![0xAC]),
        ]);
        match decode_request(&put_chars_request("unicode", split_euro)) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "€"),
            other => panic!("UTF-8 may span nested binary leaves: {other:?}"),
        }

        let split_emoji = list(vec![
            Term::Binary(vec![0xF0]),
            Term::Nil,
            list(vec![
                Term::Binary(vec![0x9F]),
                list(vec![Term::Binary(Vec::new()), Term::Binary(vec![0x99])]),
            ]),
            Term::Binary(vec![0x82]),
        ]);
        match decode_request(&put_chars_request("unicode", split_emoji)) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "🙂"),
            other => panic!("four UTF-8 leaves must form one scalar: {other:?}"),
        }

        for invalid in [
            list(vec![Term::Binary(vec![0xE2]), Term::Binary(vec![0x82])]),
            list(vec![
                Term::Binary(vec![0xE2]),
                Term::Binary(vec![0x28, 0xAC]),
            ]),
            list(vec![
                Term::Binary(vec![0xE2]),
                Term::SmallInteger(0x82),
                Term::Binary(vec![0xAC]),
            ]),
        ] {
            assert!(
                matches!(
                    decode_request(&put_chars_request("unicode", invalid)),
                    IoRequest::PutCharsFailed { .. }
                ),
                "incomplete, invalid, and integer-interrupted byte sequences must fail"
            );
        }

        let negative_zero = Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![0; 20],
        });
        match decode_request(&put_chars_request("unicode", list(vec![negative_zero]))) {
            IoRequest::PutChars { text, .. } => assert_eq!(text, "\0"),
            other => panic!("noncanonical negative BigInt zero is U+0000: {other:?}"),
        }
    }

    #[test]
    fn deeply_nested_chardata_does_not_use_the_native_stack() {
        let mut chars = Term::SmallInteger(b'A');
        for _ in 0..50_000 {
            chars = list(vec![chars]);
        }
        let request = put_chars_request("unicode", chars);

        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || match decode_request(&request) {
                IoRequest::PutChars { text, .. } => assert_eq!(text, "A"),
                other => panic!("deep valid chardata must decode: {other:?}"),
            })
            .expect("spawn small-stack decoder")
            .join()
            .expect("small-stack decoder completes");
    }

    #[test]
    fn alternating_structured_format_terms_are_scanned_linearly_on_a_small_stack() {
        let mut elements = Vec::with_capacity(100_000);
        for _ in 0..50_000 {
            elements.push(Term::Binary(b"x".to_vec()));
            elements.push(Term::SmallInteger(b'y'));
        }
        let request = format_term_request("unicode", list(elements), Vec::new());

        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || match decode_request(&request) {
                IoRequest::PutChars { text, .. } => {
                    assert_eq!(text.len(), 100_000);
                    assert!(text.starts_with("xyxy") && text.ends_with("xyxy"));
                }
                other => panic!("large alternating format must decode: {other:?}"),
            })
            .expect("spawn small-stack structured-format scanner")
            .join()
            .expect("small-stack structured-format scanner completes");
    }

    #[test]
    fn deeply_nested_request_batches_decode_without_recursion() {
        let mut request = put_chars_request("unicode", Term::Binary(b"A".to_vec()));
        for _ in 0..50_000 {
            request = requests_request(vec![request]);
        }

        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || match decode_request(&request) {
                IoRequest::Requests { requests } => {
                    assert_eq!(requests.len(), 1);
                    assert!(matches!(requests[0], IoRequest::PutChars { .. }));
                }
                other => panic!("nested batches must flatten to one leaf: {other:?}"),
            })
            .expect("spawn small-stack batch decoder")
            .join()
            .expect("small-stack batch decoder completes");
    }
}
