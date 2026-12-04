//! The typed inet socket-option model and its `Term` codec.

use erly_etf::{BigInt, Sign, Term, describe_term, expect_bool, expect_tuple_ref, term_to_i64};
use erly_symbols::Atom;

use crate::inet_opts::error::InetOptError;

// ---------------------------------------------------------------------------
// Sub-enums
// ---------------------------------------------------------------------------

/// The `active` socket mode: `{active, false | true | once | N}`.
///
/// `N` is an integer count in the range `-32768..=32767` (OTP
/// `prim_inet.erl::enc_opt_val`, the `{active, N}` clause). The `i16`
/// domain of [`Active::Count`] matches that range exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Active {
    /// `{active, false}` -- fully passive; data is read with `recv/2`.
    False,
    /// `{active, true}` -- every packet is delivered as a message.
    True,
    /// `{active, once}` -- one packet is delivered, then the socket
    /// reverts to passive.
    Once,
    /// `{active, N}` -- `N` more packets are delivered, then passive.
    /// `N` is in `-32768..=32767`.
    Count(i16),
}

/// The `packet` framing mode: `{packet, PacketType}`.
///
/// Models the framing types accepted by `inet:setopts`
/// (`prim_inet.erl::type_opt_1(packet)`). OTP treats integer `0` and the
/// atom `raw` as synonyms (both `TCP_PB_RAW`); [`Packet::Raw`] is the
/// canonical encode form and decode accepts either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Packet {
    /// `raw` (also integer `0`) -- no framing.
    Raw,
    /// `1` -- one-byte length header.
    Size1,
    /// `2` -- two-byte length header.
    Size2,
    /// `4` -- four-byte length header.
    Size4,
    /// `asn1` -- ASN.1 BER framing.
    Asn1,
    /// `cdr` -- CORBA CDR framing.
    Cdr,
    /// `sunrm` -- Sun RM framing.
    Sunrm,
    /// `fcgi` -- FastCGI framing.
    Fcgi,
    /// `tpkt` -- TPKT framing.
    Tpkt,
    /// `line` -- line-oriented framing.
    Line,
    /// `http` -- HTTP request/response framing (string values).
    Http,
    /// `httph` -- HTTP header framing (string values).
    HttpH,
    /// `http_bin` -- HTTP request/response framing (binary values).
    HttpBin,
    /// `httph_bin` -- HTTP header framing (binary values).
    HttpHBin,
    /// `ssl_tls` -- SSL/TLS record framing. OTP also accepts the
    /// obsolete `ssl` alias on decode; [`Packet::SslTls`] is the
    /// canonical encode form.
    SslTls,
}

/// The `mode` option: `{mode, list | binary}` -- how received data is
/// delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// `list` -- deliver data as a list of bytes.
    List,
    /// `binary` -- deliver data as a binary.
    Binary,
}

/// The `deliver` option: `{deliver, port | term}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Deliver {
    /// `port` -- deliver as `{S, {data, Data}}`.
    Port,
    /// `term` -- deliver as `{tcp, S, Data}` etc.
    Term,
}

/// The `send_timeout` option: `{send_timeout, N | infinity}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SendTimeout {
    /// `infinity` -- block indefinitely.
    Infinity,
    /// A timeout in milliseconds.
    Millis(u32),
}

/// The `linger` option: `{linger, {OnOff, Seconds}}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Linger {
    /// Whether lingering on close is enabled.
    pub on: bool,
    /// Linger duration in seconds (ignored when `on` is `false`).
    pub seconds: u32,
}

// ---------------------------------------------------------------------------
// InetOpt
// ---------------------------------------------------------------------------

/// A single typed inet socket option.
///
/// Each variant models one `{Name, Value}` option tuple accepted by
/// `inet:setopts/2` (and therefore `net_kernel:setopts/2`). Encode a
/// value with [`InetOpt::to_term`]; decode one with
/// [`InetOpt::from_term`]. Encode and decode round-trip: for every
/// value `x`, `InetOpt::from_term(&x.to_term()) == Ok(x)`.
///
/// The modeled set is the common gen_tcp / gen_udp option core plus the
/// IP-level scalar flags from OTP's `prim_inet.erl::type_opt_1/1`.
/// Exotic or rare options (raw socket opts, multicast membership, netns,
/// bind-to-device, SCTP) are deferred -- see `erly-dist` crate docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InetOpt {
    /// `{active, ...}` -- delivery mode.
    Active(Active),
    /// `{nodelay, bool}` -- disable Nagle's algorithm (TCP_NODELAY).
    NoDelay(bool),
    /// `{keepalive, bool}` -- enable TCP keepalive (SO_KEEPALIVE).
    KeepAlive(bool),
    /// `{packet, ...}` -- framing mode.
    Packet(Packet),
    /// `{packet_size, N}` -- max packet size for framed reads.
    PacketSize(u32),
    /// `{buffer, N}` -- driver-level user-space buffer size.
    Buffer(u32),
    /// `{recbuf, N}` -- kernel receive buffer size (SO_RCVBUF).
    RecBuf(u32),
    /// `{sndbuf, N}` -- kernel send buffer size (SO_SNDBUF).
    SndBuf(u32),
    /// `{reuseaddr, bool}` -- allow local address reuse (SO_REUSEADDR).
    ReuseAddr(bool),
    /// `{delay_send, bool}` -- queue sends instead of sending eagerly.
    DelaySend(bool),
    /// `{send_timeout, N | infinity}` -- per-send timeout.
    SendTimeout(SendTimeout),
    /// `{send_timeout_close, bool}` -- close the socket on send timeout.
    SendTimeoutClose(bool),
    /// `{high_watermark, N}` -- driver high-watermark byte count.
    HighWatermark(u32),
    /// `{low_watermark, N}` -- driver low-watermark byte count.
    LowWatermark(u32),
    /// `{linger, {OnOff, Seconds}}` -- close-time linger.
    Linger(Linger),
    /// `{mode, list | binary}` -- received-data representation.
    Mode(Mode),
    /// `{deliver, port | term}` -- delivery message shape.
    Deliver(Deliver),
    /// `{exit_on_close, bool}` -- whether to close the socket on peer
    /// close.
    ExitOnClose(bool),
    /// `{dontroute, bool}` -- bypass routing, send directly to interface
    /// (SO_DONTROUTE).
    DontRoute(bool),
    /// `{broadcast, bool}` -- permit sending of broadcast messages
    /// (SO_BROADCAST).
    Broadcast(bool),
    /// `{recvtos, bool}` -- receive IP Type-of-Service value (IP_RECVTOS).
    RecvTos(bool),
    /// `{recvtclass, bool}` -- receive IPv6 Traffic Class value
    /// (IPV6_RECVTCLASS).
    RecvTClass(bool),
    /// `{recvttl, bool}` -- receive IP Time-To-Live value (IP_RECVTTL).
    RecvTtl(bool),
    /// `{nopush, bool}` -- cork data until full segments (TCP_NOPUSH).
    NoPush(bool),
    /// `{ipv6_v6only, bool}` -- restrict AF_INET6 socket to IPv6 only
    /// (IPV6_V6ONLY).
    Ipv6V6Only(bool),
    /// `{show_econnreset, bool}` -- report `econnreset` on send to a
    /// reset peer.
    ShowEconnreset(bool),
    /// `{read_ahead, bool}` -- enable driver read-ahead buffering.
    ReadAhead(bool),
    /// `{debug, bool}` -- enable socket debugging output.
    Debug(bool),
    /// `{tos, N}` -- IP Type-of-Service (IP_TOS).
    Tos(u32),
    /// `{tclass, N}` -- IPv6 Traffic Class (IPV6_TCLASS).
    TClass(u32),
    /// `{ttl, N}` -- IP Time-To-Live (IP_TTL).
    Ttl(u32),
    /// `{priority, N}` -- socket priority (SO_PRIORITY).
    Priority(u32),
    /// `{line_delimiter, N}` -- ASCII character used as line delimiter.
    LineDelimiter(u32),
    /// `{high_msgq_watermark, N}` -- driver high-watermark for the
    /// Erlang message queue.
    HighMsgqWatermark(u32),
    /// `{low_msgq_watermark, N}` -- driver low-watermark for the
    /// Erlang message queue.
    LowMsgqWatermark(u32),
    /// `{keepcnt, N}` -- TCP keepalive probe count (TCP_KEEPCNT).
    KeepCnt(u32),
    /// `{keepidle, N}` -- TCP keepalive idle time in seconds
    /// (TCP_KEEPIDLE).
    KeepIdle(u32),
    /// `{keepintvl, N}` -- TCP keepalive probe interval in seconds
    /// (TCP_KEEPINTVL).
    KeepIntvl(u32),
    /// `{header, N}` -- extra header length for active packet mode.
    Header(u32),
    /// `{read_packets, N}` -- max packets to read per driver wakeup.
    ReadPackets(u32),
    /// `{user_timeout, N}` -- TCP user timeout in milliseconds
    /// (TCP_USER_TIMEOUT).
    UserTimeout(u32),
}

impl InetOpt {
    /// Encode this option as its `{Name, Value}` Erlang term.
    pub fn to_term(&self) -> Term {
        match self {
            InetOpt::Active(a) => opt_tuple("active", active_value_term(*a)),
            InetOpt::NoDelay(b) => opt_tuple("nodelay", bool_term(*b)),
            InetOpt::KeepAlive(b) => opt_tuple("keepalive", bool_term(*b)),
            InetOpt::Packet(p) => opt_tuple("packet", packet_value_term(*p)),
            InetOpt::PacketSize(n) => opt_tuple("packet_size", pos_int_term(*n)),
            InetOpt::Buffer(n) => opt_tuple("buffer", pos_int_term(*n)),
            InetOpt::RecBuf(n) => opt_tuple("recbuf", pos_int_term(*n)),
            InetOpt::SndBuf(n) => opt_tuple("sndbuf", pos_int_term(*n)),
            InetOpt::ReuseAddr(b) => opt_tuple("reuseaddr", bool_term(*b)),
            InetOpt::DelaySend(b) => opt_tuple("delay_send", bool_term(*b)),
            InetOpt::SendTimeout(t) => opt_tuple("send_timeout", send_timeout_value_term(*t)),
            InetOpt::SendTimeoutClose(b) => opt_tuple("send_timeout_close", bool_term(*b)),
            InetOpt::HighWatermark(n) => opt_tuple("high_watermark", pos_int_term(*n)),
            InetOpt::LowWatermark(n) => opt_tuple("low_watermark", pos_int_term(*n)),
            InetOpt::Linger(l) => opt_tuple("linger", linger_value_term(*l)),
            InetOpt::Mode(m) => opt_tuple("mode", mode_value_term(*m)),
            InetOpt::Deliver(d) => opt_tuple("deliver", deliver_value_term(*d)),
            InetOpt::ExitOnClose(b) => opt_tuple("exit_on_close", bool_term(*b)),
            InetOpt::DontRoute(b) => opt_tuple("dontroute", bool_term(*b)),
            InetOpt::Broadcast(b) => opt_tuple("broadcast", bool_term(*b)),
            InetOpt::RecvTos(b) => opt_tuple("recvtos", bool_term(*b)),
            InetOpt::RecvTClass(b) => opt_tuple("recvtclass", bool_term(*b)),
            InetOpt::RecvTtl(b) => opt_tuple("recvttl", bool_term(*b)),
            InetOpt::NoPush(b) => opt_tuple("nopush", bool_term(*b)),
            InetOpt::Ipv6V6Only(b) => opt_tuple("ipv6_v6only", bool_term(*b)),
            InetOpt::ShowEconnreset(b) => opt_tuple("show_econnreset", bool_term(*b)),
            InetOpt::ReadAhead(b) => opt_tuple("read_ahead", bool_term(*b)),
            InetOpt::Debug(b) => opt_tuple("debug", bool_term(*b)),
            InetOpt::Tos(n) => opt_tuple("tos", pos_int_term(*n)),
            InetOpt::TClass(n) => opt_tuple("tclass", pos_int_term(*n)),
            InetOpt::Ttl(n) => opt_tuple("ttl", pos_int_term(*n)),
            InetOpt::Priority(n) => opt_tuple("priority", pos_int_term(*n)),
            InetOpt::LineDelimiter(n) => opt_tuple("line_delimiter", pos_int_term(*n)),
            InetOpt::HighMsgqWatermark(n) => opt_tuple("high_msgq_watermark", pos_int_term(*n)),
            InetOpt::LowMsgqWatermark(n) => opt_tuple("low_msgq_watermark", pos_int_term(*n)),
            InetOpt::KeepCnt(n) => opt_tuple("keepcnt", pos_int_term(*n)),
            InetOpt::KeepIdle(n) => opt_tuple("keepidle", pos_int_term(*n)),
            InetOpt::KeepIntvl(n) => opt_tuple("keepintvl", pos_int_term(*n)),
            InetOpt::Header(n) => opt_tuple("header", pos_int_term(*n)),
            InetOpt::ReadPackets(n) => opt_tuple("read_packets", pos_int_term(*n)),
            InetOpt::UserTimeout(n) => opt_tuple("user_timeout", pos_int_term(*n)),
        }
    }

    /// Decode a single `{Name, Value}` option term.
    ///
    /// # Errors
    ///
    /// Fails loud with a typed [`InetOptError`] on any mismatch: a
    /// non-2-tuple term, a non-atom name, an unmodeled option name, a
    /// value of the wrong shape, or an out-of-range integer. No shape is
    /// coerced or fabricated.
    pub fn from_term(t: &Term) -> Result<InetOpt, InetOptError> {
        let elems = match t {
            Term::Tuple(e) if e.len() == 2 => e,
            other => {
                return Err(InetOptError::NotOptionTuple {
                    got: describe_term(other),
                });
            }
        };
        let name = match &elems[0] {
            Term::Atom(a) => a.as_str(),
            other => {
                return Err(InetOptError::NonAtomName {
                    got: describe_term(other),
                });
            }
        };
        let value = &elems[1];
        match name {
            "active" => Ok(InetOpt::Active(decode_active(value)?)),
            "nodelay" => Ok(InetOpt::NoDelay(decode_bool("nodelay", value)?)),
            "keepalive" => Ok(InetOpt::KeepAlive(decode_bool("keepalive", value)?)),
            "packet" => Ok(InetOpt::Packet(decode_packet(value)?)),
            "packet_size" => Ok(InetOpt::PacketSize(decode_u32("packet_size", value)?)),
            "buffer" => Ok(InetOpt::Buffer(decode_u32("buffer", value)?)),
            "recbuf" => Ok(InetOpt::RecBuf(decode_u32("recbuf", value)?)),
            "sndbuf" => Ok(InetOpt::SndBuf(decode_u32("sndbuf", value)?)),
            "reuseaddr" => Ok(InetOpt::ReuseAddr(decode_bool("reuseaddr", value)?)),
            "delay_send" => Ok(InetOpt::DelaySend(decode_bool("delay_send", value)?)),
            "send_timeout" => Ok(InetOpt::SendTimeout(decode_send_timeout(value)?)),
            "send_timeout_close" => Ok(InetOpt::SendTimeoutClose(decode_bool(
                "send_timeout_close",
                value,
            )?)),
            "high_watermark" => Ok(InetOpt::HighWatermark(decode_u32("high_watermark", value)?)),
            "low_watermark" => Ok(InetOpt::LowWatermark(decode_u32("low_watermark", value)?)),
            "linger" => Ok(InetOpt::Linger(decode_linger(value)?)),
            "mode" => Ok(InetOpt::Mode(decode_mode(value)?)),
            "deliver" => Ok(InetOpt::Deliver(decode_deliver(value)?)),
            "exit_on_close" => Ok(InetOpt::ExitOnClose(decode_bool("exit_on_close", value)?)),
            "dontroute" => Ok(InetOpt::DontRoute(decode_bool("dontroute", value)?)),
            "broadcast" => Ok(InetOpt::Broadcast(decode_bool("broadcast", value)?)),
            "recvtos" => Ok(InetOpt::RecvTos(decode_bool("recvtos", value)?)),
            "recvtclass" => Ok(InetOpt::RecvTClass(decode_bool("recvtclass", value)?)),
            "recvttl" => Ok(InetOpt::RecvTtl(decode_bool("recvttl", value)?)),
            "nopush" => Ok(InetOpt::NoPush(decode_bool("nopush", value)?)),
            "ipv6_v6only" => Ok(InetOpt::Ipv6V6Only(decode_bool("ipv6_v6only", value)?)),
            "show_econnreset" => Ok(InetOpt::ShowEconnreset(decode_bool(
                "show_econnreset",
                value,
            )?)),
            "read_ahead" => Ok(InetOpt::ReadAhead(decode_bool("read_ahead", value)?)),
            "debug" => Ok(InetOpt::Debug(decode_bool("debug", value)?)),
            "tos" => Ok(InetOpt::Tos(decode_u32("tos", value)?)),
            "tclass" => Ok(InetOpt::TClass(decode_u32("tclass", value)?)),
            "ttl" => Ok(InetOpt::Ttl(decode_u32("ttl", value)?)),
            "priority" => Ok(InetOpt::Priority(decode_u32("priority", value)?)),
            "line_delimiter" => Ok(InetOpt::LineDelimiter(decode_u32("line_delimiter", value)?)),
            "high_msgq_watermark" => Ok(InetOpt::HighMsgqWatermark(decode_u32(
                "high_msgq_watermark",
                value,
            )?)),
            "low_msgq_watermark" => Ok(InetOpt::LowMsgqWatermark(decode_u32(
                "low_msgq_watermark",
                value,
            )?)),
            "keepcnt" => Ok(InetOpt::KeepCnt(decode_u32("keepcnt", value)?)),
            "keepidle" => Ok(InetOpt::KeepIdle(decode_u32("keepidle", value)?)),
            "keepintvl" => Ok(InetOpt::KeepIntvl(decode_u32("keepintvl", value)?)),
            "header" => Ok(InetOpt::Header(decode_u32("header", value)?)),
            "read_packets" => Ok(InetOpt::ReadPackets(decode_u32("read_packets", value)?)),
            "user_timeout" => Ok(InetOpt::UserTimeout(decode_u32("user_timeout", value)?)),
            _ => Err(InetOptError::UnknownOption {
                name: name.to_owned(),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// Option-list codec
// ---------------------------------------------------------------------------

/// Encode a slice of options as a proper Erlang list term.
///
/// An empty slice encodes to `Term::Nil` (the canonical empty list),
/// matching what OTP's `term_to_binary/1` produces for `[]`.
pub fn opts_to_term(opts: &[InetOpt]) -> Term {
    if opts.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: opts.iter().map(InetOpt::to_term).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Decode a proper list of `{Name, Value}` option terms.
///
/// # Errors
///
/// Returns [`InetOptError::NotOptionList`] when `t` is neither `Nil`
/// nor a proper list, or propagates the per-option decode error from
/// [`InetOpt::from_term`] for the first malformed entry.
pub fn opts_from_term(t: &Term) -> Result<Vec<InetOpt>, InetOptError> {
    let elems: &[Term] = match t {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.as_slice(),
        other => {
            return Err(InetOptError::NotOptionList {
                got: describe_term(other),
            });
        }
    };
    elems.iter().map(InetOpt::from_term).collect()
}

// ---------------------------------------------------------------------------
// Encode helpers
// ---------------------------------------------------------------------------

/// Build a `{Name, Value}` option tuple.
fn opt_tuple(name: &str, value: Term) -> Term {
    Term::Tuple(vec![Term::Atom(Atom::known(name)), value])
}

/// Build a boolean atom term (`true` / `false`).
fn bool_term(b: bool) -> Term {
    Term::Atom(Atom::known(if b { "true" } else { "false" }))
}

/// Encode a non-negative `u32` as the narrowest ETF integer term that
/// holds it: `SmallInteger` (0..=255), `Integer` (fits `i32`), or a
/// positive `BigInt`. Mirrors the `u64_to_pos_integer_term` idiom in
/// the distribution and storage entry points, narrowed to `u32`.
fn pos_int_term(n: u32) -> Term {
    if let Ok(b) = u8::try_from(n) {
        Term::SmallInteger(b)
    } else if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        let mut digits = n.to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

/// Encode a signed `i16` (the `active` count domain) as the narrowest
/// ETF integer term. Non-negative values in `0..=255` use
/// `SmallInteger`; everything else (including negatives) fits `i32`.
fn signed_int_term(n: i16) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(i32::from(n))
    }
}

fn active_value_term(a: Active) -> Term {
    match a {
        Active::False => Term::Atom(Atom::known("false")),
        Active::True => Term::Atom(Atom::known("true")),
        Active::Once => Term::Atom(Atom::known("once")),
        Active::Count(n) => signed_int_term(n),
    }
}

fn packet_value_term(p: Packet) -> Term {
    match p {
        Packet::Raw => Term::Atom(Atom::known("raw")),
        Packet::Size1 => Term::SmallInteger(1),
        Packet::Size2 => Term::SmallInteger(2),
        Packet::Size4 => Term::SmallInteger(4),
        Packet::Asn1 => Term::Atom(Atom::known("asn1")),
        Packet::Cdr => Term::Atom(Atom::known("cdr")),
        Packet::Sunrm => Term::Atom(Atom::known("sunrm")),
        Packet::Fcgi => Term::Atom(Atom::known("fcgi")),
        Packet::Tpkt => Term::Atom(Atom::known("tpkt")),
        Packet::Line => Term::Atom(Atom::known("line")),
        Packet::Http => Term::Atom(Atom::known("http")),
        Packet::HttpH => Term::Atom(Atom::known("httph")),
        Packet::HttpBin => Term::Atom(Atom::known("http_bin")),
        Packet::HttpHBin => Term::Atom(Atom::known("httph_bin")),
        Packet::SslTls => Term::Atom(Atom::known("ssl_tls")),
    }
}

fn mode_value_term(m: Mode) -> Term {
    match m {
        Mode::List => Term::Atom(Atom::known("list")),
        Mode::Binary => Term::Atom(Atom::known("binary")),
    }
}

fn deliver_value_term(d: Deliver) -> Term {
    match d {
        Deliver::Port => Term::Atom(Atom::known("port")),
        Deliver::Term => Term::Atom(Atom::known("term")),
    }
}

fn send_timeout_value_term(t: SendTimeout) -> Term {
    match t {
        SendTimeout::Infinity => Term::Atom(Atom::known("infinity")),
        SendTimeout::Millis(ms) => pos_int_term(ms),
    }
}

fn linger_value_term(l: Linger) -> Term {
    Term::Tuple(vec![bool_term(l.on), pos_int_term(l.seconds)])
}

// ---------------------------------------------------------------------------
// Decode helpers
// ---------------------------------------------------------------------------

fn decode_bool(option: &'static str, t: &Term) -> Result<bool, InetOptError> {
    expect_bool(t).map_err(|got| InetOptError::BadValue { option, got })
}

/// Classify an integer term, preserving its integer kind through range
/// checks.
///
/// `None` means the term is not an integer at all -- a shape error for the
/// caller's `BadValue`. Any integer, of any magnitude or sign, keeps the
/// range classification: values outside `i64` clamp toward `i64::MAX` /
/// `i64::MIN` for the diagnostic field, matching
/// [`InetOptError::ValueOutOfRange`]'s documented clamping.
fn integer_value(t: &Term) -> Option<i64> {
    match t {
        Term::SmallInteger(v) => Some(i64::from(*v)),
        Term::Integer(v) => Some(i64::from(*v)),
        Term::BigInt(_) => Some(match erly_etf::term_to_i64(t) {
            Some(v) => v,
            None => match t {
                Term::BigInt(b) if b.sign == Sign::Negative => i64::MIN,
                _ => i64::MAX,
            },
        }),
        _ => None,
    }
}

/// Decode an integer term into `u32`, surfacing any out-of-range integer as
/// [`InetOptError::ValueOutOfRange`] rather than truncating or reporting a
/// wrong value shape.
fn decode_u32(option: &'static str, t: &Term) -> Result<u32, InetOptError> {
    let v = integer_value(t).ok_or_else(|| InetOptError::BadValue {
        option,
        got: describe_term(t),
    })?;
    u32::try_from(v).map_err(|_| InetOptError::ValueOutOfRange { option, value: v })
}

fn decode_active(t: &Term) -> Result<Active, InetOptError> {
    if let Term::Atom(a) = t {
        return match a.as_str() {
            "false" => Ok(Active::False),
            "true" => Ok(Active::True),
            "once" => Ok(Active::Once),
            _ => Err(InetOptError::BadValue {
                option: "active",
                got: describe_term(t),
            }),
        };
    }
    // Integer form: `{active, N}` with N in -32768..=32767.
    let v = integer_value(t).ok_or_else(|| InetOptError::BadValue {
        option: "active",
        got: describe_term(t),
    })?;
    let n = i16::try_from(v).map_err(|_| InetOptError::ValueOutOfRange {
        option: "active",
        value: v,
    })?;
    Ok(Active::Count(n))
}

fn decode_packet(t: &Term) -> Result<Packet, InetOptError> {
    // Integer forms: 0 (== raw), 1, 2, 4.
    if let Some(v) = term_to_i64(t) {
        return match v {
            0 => Ok(Packet::Raw),
            1 => Ok(Packet::Size1),
            2 => Ok(Packet::Size2),
            4 => Ok(Packet::Size4),
            _ => Err(InetOptError::BadValue {
                option: "packet",
                got: describe_term(t),
            }),
        };
    }
    if let Term::Atom(a) = t {
        return match a.as_str() {
            "raw" => Ok(Packet::Raw),
            "asn1" => Ok(Packet::Asn1),
            "cdr" => Ok(Packet::Cdr),
            "sunrm" => Ok(Packet::Sunrm),
            "fcgi" => Ok(Packet::Fcgi),
            "tpkt" => Ok(Packet::Tpkt),
            "line" => Ok(Packet::Line),
            "http" => Ok(Packet::Http),
            "httph" => Ok(Packet::HttpH),
            "http_bin" => Ok(Packet::HttpBin),
            "httph_bin" => Ok(Packet::HttpHBin),
            // `ssl` is OTP's obsolete alias for `ssl_tls`.
            "ssl" | "ssl_tls" => Ok(Packet::SslTls),
            _ => Err(InetOptError::BadValue {
                option: "packet",
                got: describe_term(t),
            }),
        };
    }
    Err(InetOptError::BadValue {
        option: "packet",
        got: describe_term(t),
    })
}

fn decode_mode(t: &Term) -> Result<Mode, InetOptError> {
    match t {
        Term::Atom(a) if a.as_str() == "list" => Ok(Mode::List),
        Term::Atom(a) if a.as_str() == "binary" => Ok(Mode::Binary),
        other => Err(InetOptError::BadValue {
            option: "mode",
            got: describe_term(other),
        }),
    }
}

fn decode_deliver(t: &Term) -> Result<Deliver, InetOptError> {
    match t {
        Term::Atom(a) if a.as_str() == "port" => Ok(Deliver::Port),
        Term::Atom(a) if a.as_str() == "term" => Ok(Deliver::Term),
        other => Err(InetOptError::BadValue {
            option: "deliver",
            got: describe_term(other),
        }),
    }
}

fn decode_send_timeout(t: &Term) -> Result<SendTimeout, InetOptError> {
    if let Term::Atom(a) = t {
        if a.as_str() == "infinity" {
            return Ok(SendTimeout::Infinity);
        }
        return Err(InetOptError::BadValue {
            option: "send_timeout",
            got: describe_term(t),
        });
    }
    let v = integer_value(t).ok_or_else(|| InetOptError::BadValue {
        option: "send_timeout",
        got: describe_term(t),
    })?;
    let ms = u32::try_from(v).map_err(|_| InetOptError::ValueOutOfRange {
        option: "send_timeout",
        value: v,
    })?;
    Ok(SendTimeout::Millis(ms))
}

fn decode_linger(t: &Term) -> Result<Linger, InetOptError> {
    let elems = expect_tuple_ref(t, 2).map_err(|got| InetOptError::BadValue {
        option: "linger",
        got,
    })?;
    let on = expect_bool(&elems[0]).map_err(|got| InetOptError::BadValue {
        option: "linger",
        got,
    })?;
    let secs = integer_value(&elems[1]).ok_or_else(|| InetOptError::BadValue {
        option: "linger",
        got: describe_term(&elems[1]),
    })?;
    let seconds = u32::try_from(secs).map_err(|_| InetOptError::ValueOutOfRange {
        option: "linger",
        value: secs,
    })?;
    Ok(Linger { on, seconds })
}
