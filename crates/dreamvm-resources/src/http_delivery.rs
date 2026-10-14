//! Parsed-HTTP delivery model for the `{packet, http | http_bin}` inet modes.
//!
//! A socket in `http` or `http_bin` mode parses one HTTP line per packet into a
//! [`HttpParsed`] structure (raw byte slices, mode-agnostic) and then renders it
//! as the Erlang tuple `gen_tcp:recv` or the active `{http, S, _}` message
//! delivers. The parser itself lives in `dreamvm-bif-inet`, a port of OTP's
//! `packet_parse_http`; this module owns just the parsed data model and the term
//! build (the `http_*_inetdrv` shapes built by OTP's `inet_drv.c`).
//!
//! # Placement
//!
//! These types cross the active-mode reader-task boundary inside a
//! [`crate::socket_delivery::SocketMessage::FramedHttp`]: the reader task
//! (`dreamvm-bif-inet`) parses each line but ships the `HttpParsed` structure as
//! raw data. The deferred builder constructs the resulting tuple under the
//! destination's complete root inventory. Building charlist fields in the
//! reader task would allocate outside the process owner.
//!
//! This crate is the lowest shared home of the producer (`dreamvm-bif-inet`)
//! and the consumer (`dreamvm-sched`), so it is the natural home for the shared
//! delivery model, by the same rationale that places
//! [`crate::socket_delivery::SocketMessage`] here. The atoms are built
//! content-addressed via `erly_symbols::Atom`, the same interner-free pattern the
//! async-BIF trap registry uses for its `{error, closed}` resume term, so this
//! module needs no VM atom table.
//!
//! `http` and `http_bin` differ only in how string fields render: `http`
//! produces charlists, `http_bin` produces binaries (OTP `http_load_string`).
//! The parser hands back raw byte slices; the binary-versus-charlist choice
//! lives here, in the prepared HTTP payload plans and deferred builder.

use dreamvm_error::DeferredMessageBuilder;
use dreamvm_error::{DeferredMessageBuildDisposition, PreparedDeferredMessageBuild};

use crate::socket_delivery::SocketIdentity;
use dreamvm_term::{
    BuiltTerm, ExecutionWord, OwnedBinaryBytes, PreparedTermBuildPlan, RegionSetTermBuildRejection,
    TermBuilder,
};

use crate::socket_delivery::SocketKind;

/// Maximum HTTP charlist cells built by one owner-process continuation slice.
///
/// One cell is charged as one reduction. The bound is deliberately much
/// smaller than the ordinary 4,000-reduction process turn so a single large
/// request target or header value cannot monopolise the scheduler.
pub const HTTP_CHARLIST_CELLS_PER_SLICE: usize = 256;

/// A parsed HTTP version `{Major, Minor}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpVersion {
    /// Major version digit (the `1` of `HTTP/1.1`).
    pub major: u32,
    /// Minor version digit (the trailing `1` of `HTTP/1.1`).
    pub minor: u32,
}

/// A parsed request-URI, mirroring OTP's `PacketHttpURI` cases and the tuple
/// shapes built by `http_load_uri`. String fields hold raw byte slices so the
/// term-build site can render them as charlist or binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpUri {
    /// `'*'`: the asterisk-form request target.
    Star,
    /// `{abs_path, Path}`.
    AbsPath(Vec<u8>),
    /// `{absoluteURI, Scheme, Host, Port, Path}` where `Scheme` is `http` or
    /// `https` and `Port` is `Some(n)` or `None` (mapped to `undefined`).
    AbsoluteUri {
        /// `true` for `https://`, `false` for `http://`.
        https: bool,
        /// Host portion (may be a bracketed IPv6 literal).
        host: Vec<u8>,
        /// Port, or `None` when absent, non-numeric, or zero (mapped to
        /// `undefined`).
        port: Option<u32>,
        /// Path portion (defaults to `/` when the URI has none).
        path: Vec<u8>,
    },
    /// `{scheme, Scheme, String}`: a `scheme:rest` target that is not http(s).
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
    /// an unknown one (with `FieldNum = 0`). `reserved` keeps the original-case
    /// header name as received. `value` is the trimmed-leading value bytes.
    Header {
        /// `Ok((field_num, atom_name))` for a known header, `Err(name_bytes)`
        /// for an unknown one (`FieldNum = 0`).
        field: Result<(usize, &'static str), Vec<u8>>,
        /// The original-case header name as received (the `Reserved` field).
        reserved: Vec<u8>,
        /// The header value with leading whitespace trimmed.
        value: Vec<u8>,
    },
    /// `http_eoh` -- the blank line ending the header block.
    Eoh,
    /// `{http_error, Line}` -- a malformed line. `line` is the original line
    /// bytes including any trailing CRLF, exactly as OTP returns them.
    Error(Vec<u8>),
}

fn string_field(parsed: &HttpParsed, index: usize) -> Option<&[u8]> {
    match parsed {
        HttpParsed::Request { method, uri, .. } => {
            let mut fields: [Option<&[u8]>; 4] = [None; 4];
            let mut len = 0;
            if let Err(bytes) = method {
                fields[len] = Some(bytes);
                len += 1;
            }
            match uri {
                HttpUri::Star => {}
                HttpUri::AbsPath(path) | HttpUri::String(path) => {
                    fields[len] = Some(path);
                }
                HttpUri::AbsoluteUri { host, path, .. } => {
                    fields[len] = Some(host);
                    fields[len + 1] = Some(path);
                }
                HttpUri::Scheme { scheme, rest } => {
                    fields[len] = Some(scheme);
                    fields[len + 1] = Some(rest);
                }
            }
            fields.into_iter().flatten().nth(index)
        }
        HttpParsed::Response { phrase, .. } => (index == 0).then_some(phrase),
        HttpParsed::Header {
            field,
            reserved,
            value,
        } => match (field, index) {
            (Err(name), 0) => Some(name),
            (Err(_), 1) => Some(reserved),
            (Err(_), 2) => Some(value),
            (Ok(_), 0) => Some(reserved),
            (Ok(_), 1) => Some(value),
            _ => None,
        },
        HttpParsed::Eoh => None,
        HttpParsed::Error(line) => (index == 0).then_some(line),
    }
}

fn selected_http_atom<'build>(
    builder: &mut TermBuilder<'build>,
    name: &str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    builder.atom(atom)
}

fn selected_http_uri<'build>(
    builder: &mut TermBuilder<'build>,
    uri: &HttpUri,
    strings: &mut impl Iterator<Item = BuiltTerm<'build>>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match uri {
        HttpUri::Star => selected_http_atom(builder, "*"),
        HttpUri::AbsPath(_) => {
            let tag = selected_http_atom(builder, "abs_path")?;
            let path = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, path])
        }
        HttpUri::AbsoluteUri { https, port, .. } => {
            let tag = selected_http_atom(builder, "absoluteURI")?;
            let scheme = selected_http_atom(builder, if *https { "https" } else { "http" })?;
            let host = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let port = match port {
                Some(port) => builder.unsigned_integer(u64::from(*port))?,
                None => selected_http_atom(builder, "undefined")?,
            };
            let path = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, scheme, host, port, path])
        }
        HttpUri::Scheme { .. } => {
            let tag = selected_http_atom(builder, "scheme")?;
            let scheme = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let rest = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, scheme, rest])
        }
        HttpUri::String(_) => strings
            .next()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm),
    }
}

fn selected_http_payload<'build>(
    builder: &mut TermBuilder<'build>,
    parsed: &HttpParsed,
    mut strings: impl Iterator<Item = BuiltTerm<'build>>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let payload = match parsed {
        HttpParsed::Request {
            method,
            uri,
            version,
        } => {
            let tag = selected_http_atom(builder, "http_request")?;
            let method = match method {
                Ok(method) => selected_http_atom(builder, method)?,
                Err(_) => strings
                    .next()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            };
            let uri = selected_http_uri(builder, uri, &mut strings)?;
            let major = builder.unsigned_integer(u64::from(version.major))?;
            let minor = builder.unsigned_integer(u64::from(version.minor))?;
            let version = builder.tuple(&[major, minor])?;
            builder.tuple(&[tag, method, uri, version])?
        }
        HttpParsed::Response {
            version, status, ..
        } => {
            let tag = selected_http_atom(builder, "http_response")?;
            let major = builder.unsigned_integer(u64::from(version.major))?;
            let minor = builder.unsigned_integer(u64::from(version.minor))?;
            let version = builder.tuple(&[major, minor])?;
            let status = builder.unsigned_integer(u64::from(*status))?;
            let phrase = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, version, status, phrase])?
        }
        HttpParsed::Header { field, .. } => {
            let tag = selected_http_atom(builder, "http_header")?;
            let (field_num, field) = match field {
                Ok((field_num, field)) => (
                    builder.unsigned_integer(
                        u64::try_from(*field_num)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    )?,
                    selected_http_atom(builder, field)?,
                ),
                Err(_) => (
                    builder.small(0)?,
                    strings
                        .next()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                ),
            };
            let reserved = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let value = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, field_num, field, reserved, value])?
        }
        HttpParsed::Eoh => selected_http_atom(builder, "http_eoh")?,
        HttpParsed::Error(_) => {
            let tag = selected_http_atom(builder, "http_error")?;
            let line = strings
                .next()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            builder.tuple(&[tag, line])?
        }
    };
    if strings.next().is_some() {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    Ok(payload)
}

/// Prepare one selected active `http_bin` mailbox message.
///
/// Parsed bytes and the socket resource remain host-owned until this rootless
/// plan enters the exact destination transaction. Unlike `http`, every string
/// field is a binary, so the complete message has no incremental cons spine.
#[doc(hidden)]
pub fn prepare_selected_http_bin_message_plan(
    parsed: &HttpParsed,
    socket: &SocketIdentity,
    kind: SocketKind,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let socket = socket.clone();
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        #[cfg(not(test))]
        let mut fields = {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(3)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            fields
        };
        // At most an unknown method plus two URI fields, or an unknown
        // header plus its original name and value.
        #[cfg(test)]
        let mut fields = [None; 3];
        let mut field = 0usize;
        while let Some(bytes) = string_field(parsed, field) {
            let built = builder.binary(OwnedBinaryBytes::from_vec(bytes.to_vec()))?;
            #[cfg(not(test))]
            fields.push(built);
            #[cfg(test)]
            {
                fields[field] = Some(built);
            }
            field = field
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        #[cfg(not(test))]
        let fields = fields.into_iter();
        #[cfg(test)]
        let fields = fields.iter().flatten().copied();
        let payload = selected_http_payload(builder, parsed, fields)?;
        let tag = selected_http_atom(
            builder,
            if matches!(kind, SocketKind::Ssl) {
                "https"
            } else {
                "http"
            },
        )?;
        let socket = socket.build(builder)?;
        let message = builder.tuple(&[tag, socket, payload])?;
        builder.select_result(message)
    })
}

/// Prepare the passive notification that immediately follows a numeric
/// active-mode delivery when its counter reaches zero.
#[doc(hidden)]
pub fn prepare_selected_http_passive_plan(
    socket: &SocketIdentity,
    kind: SocketKind,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let socket = socket.clone();
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let tag = selected_http_atom(
            builder,
            match kind {
                SocketKind::Tcp => "tcp_passive",
                SocketKind::Ssl => "ssl_passive",
                SocketKind::Udp => "udp_passive",
                SocketKind::Sctp => "sctp_passive",
            },
        )?;
        let socket = socket.build(builder)?;
        let message = builder.tuple(&[tag, socket])?;
        builder.select_result(message)
    })
}

/// Selected active-HTTP owner continuation.
///
/// The parser bytes and resource identity remain process independent. Only
/// `built` and `current` are resident roots, and one pass adds at most
/// [`HTTP_CHARLIST_CELLS_PER_SLICE`] cons cells before yielding.
/// Each field preserves its original bytes and order across continuation slices.
pub struct SelectedDeferredHttpMessageBuilder {
    parsed: HttpParsed,
    socket: SocketIdentity,
    kind: SocketKind,
    emit_passive: bool,
    field: usize,
    next_byte: usize,
    nil: ExecutionWord,
    current: Option<ExecutionWord>,
    built: Vec<ExecutionWord>,
}

impl SelectedDeferredHttpMessageBuilder {
    /// Prepare one selected owner-process builder without publishing its
    /// mailbox placeholder.
    ///
    /// # Errors
    ///
    /// Returns the untouched parsed message and socket if builder storage
    /// cannot be reserved. No mailbox placeholder has been published.
    #[allow(
        clippy::result_large_err,
        reason = "storage rejection returns the original parsed message and socket owners without allocating"
    )]
    pub fn try_new(
        parsed: HttpParsed,
        socket: SocketIdentity,
        kind: SocketKind,
        emit_passive: bool,
        nil: ExecutionWord,
    ) -> Result<Self, (HttpParsed, SocketIdentity)> {
        let mut built = Vec::new();
        if built.try_reserve_exact(4).is_err() {
            return Err((parsed, socket));
        }
        let current = string_field(&parsed, 0).map(|_| nil);
        let next_byte = string_field(&parsed, 0).map_or(0, <[u8]>::len);
        Ok(Self {
            parsed,
            socket,
            kind,
            emit_passive,
            field: 0,
            next_byte,
            nil,
            current,
            built,
        })
    }

    fn root_count(&self) -> usize {
        self.built.len() + usize::from(self.current.is_some())
    }

    fn local_roots(&self) -> Result<Box<[usize]>, RegionSetTermBuildRejection> {
        let count = self.root_count();
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        roots.extend(0..count);
        Ok(roots.into_boxed_slice())
    }

    fn prepare_plan(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let root_count = self.root_count();
        let local_roots = self.local_roots()?;
        let Some(bytes) = string_field(&self.parsed, self.field) else {
            return self.prepare_complete(root_count, local_roots, 0, None);
        };
        let count = self.next_byte.min(HTTP_CHARLIST_CELLS_PER_SLICE);
        let start = self.next_byte - count;
        let completes_field = start == 0;
        let completes_message =
            completes_field && string_field(&self.parsed, self.field + 1).is_none();
        if completes_message {
            self.prepare_complete(
                root_count,
                local_roots,
                count as u32,
                Some(&bytes[start..self.next_byte]),
            )
        } else {
            let current_ordinal = self.built.len();
            let bytes = &bytes[start..self.next_byte];
            let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                let mut tail = builder.existing(
                    roots
                        .get(current_ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                for byte in bytes.iter().rev().copied() {
                    let head = builder.small(i64::from(byte))?;
                    tail = builder.cons(head, tail)?;
                }
                builder.select_result(tail)
            })?;
            Ok(PreparedDeferredMessageBuild::new(
                plan,
                local_roots,
                count as u32,
                DeferredMessageBuildDisposition::Yielded,
            ))
        }
    }

    fn prepare_complete(
        &self,
        root_count: usize,
        local_roots: Box<[usize]>,
        reductions: u32,
        final_bytes: Option<&[u8]>,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let parsed = &self.parsed;
        let socket = self.socket.clone();
        let kind = self.kind;
        let emit_passive = self.emit_passive;
        let built_count = self.built.len();
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            #[cfg(not(test))]
            let mut fields = {
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(built_count + usize::from(final_bytes.is_some()))
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                fields
            };
            #[cfg(test)]
            let mut fields = [None; 3];
            #[cfg(not(test))]
            for index in 0..built_count {
                fields.push(
                    builder.existing(
                        roots
                            .get(index)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                );
            }
            #[cfg(test)]
            for (index, field) in fields[..built_count].iter_mut().enumerate() {
                *field = Some(
                    builder.existing(
                        roots
                            .get(index)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                );
            }
            if let Some(bytes) = final_bytes {
                let mut tail = builder.existing(
                    roots
                        .get(built_count)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                for byte in bytes.iter().rev().copied() {
                    let head = builder.small(i64::from(byte))?;
                    tail = builder.cons(head, tail)?;
                }
                #[cfg(not(test))]
                fields.push(tail);
                #[cfg(test)]
                {
                    fields[built_count] = Some(tail);
                }
            }
            #[cfg(not(test))]
            let fields = fields.into_iter();
            #[cfg(test)]
            let fields = fields.iter().flatten().copied();
            let payload = selected_http_payload(builder, parsed, fields)?;
            let data_tag = selected_http_atom(
                builder,
                if matches!(kind, SocketKind::Ssl) {
                    "https"
                } else {
                    "http"
                },
            )?;
            let socket = socket.build(builder)?;
            let data = builder.tuple(&[data_tag, socket, payload])?;
            let messages = if emit_passive {
                let passive_tag = selected_http_atom(
                    builder,
                    match kind {
                        SocketKind::Tcp => "tcp_passive",
                        SocketKind::Ssl => "ssl_passive",
                        SocketKind::Udp => "udp_passive",
                        SocketKind::Sctp => "sctp_passive",
                    },
                )?;
                let passive = builder.tuple(&[passive_tag, socket])?;
                builder.tuple(&[data, passive])?
            } else {
                builder.tuple(&[data])?
            };
            builder.select_result(messages)
        })?;
        Ok(PreparedDeferredMessageBuild::new(
            plan,
            local_roots,
            reductions,
            DeferredMessageBuildDisposition::Complete {
                message_count: 1 + usize::from(emit_passive),
            },
        ))
    }
}

impl DeferredMessageBuilder for SelectedDeferredHttpMessageBuilder {
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        self.prepare_plan()
    }

    fn selected_partial_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        self.current.as_mut()
    }

    fn commit_selected_yield(&mut self) {
        self.next_byte = self.next_byte.saturating_sub(HTTP_CHARLIST_CELLS_PER_SLICE);
        if self.next_byte != 0 {
            return;
        }
        let current = self
            .current
            .take()
            .expect("a yielded HTTP field retains its partial root");
        debug_assert!(self.built.len() < self.built.capacity());
        self.built.push(current);
        self.field += 1;
        self.next_byte = string_field(&self.parsed, self.field).map_or(0, <[u8]>::len);
        self.current = string_field(&self.parsed, self.field).map(|_| self.nil);
    }

    fn execution_word_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut ExecutionWord> + '_> {
        Box::new(self.built.iter_mut().chain(self.current.iter_mut()))
    }

    fn term_root_count(&self) -> usize {
        self.root_count()
    }
}

#[cfg(test)]
#[path = "http_delivery_perf.rs"]
mod perf;
