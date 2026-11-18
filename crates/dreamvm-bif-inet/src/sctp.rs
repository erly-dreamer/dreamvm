//! BIF bodies for the classic `gen_sctp` module.
//!
//! ## Why this is native
//!
//! `gen_sctp:open/1` reaches the inet port driver through
//! `inet_sctp:open/1 -> inet:open_bind/8 -> prim_inet:open/3`, and DREAM hosts
//! no `inet_drv` port-driver protocol, so the whole module answered
//! `{error, eafnosupport}`. Unlike `gen_tcp` and `gen_udp`, OTP 29.0.5 gives
//! `gen_sctp` no `inet_backend => socket` clause.
//! `lib/kernel/src/gen_sctp.erl` has no socket-backend path, and
//! `inet_sctp.erl` calls `prim_inet` throughout,
//! so the module cannot be routed onto DREAM's modern `socket` host either. The
//! high-level entry points are therefore intercepted, exactly as `gen_tcp` and
//! `gen_udp` are.
//!
//! ## Design
//!
//! An SCTP descriptor is a [`crate::resource::DatagramSocket::Sctp`] living in
//! the same per-VM registry as `gen_udp`, so registry lookup, `inet:close/1`,
//! `inet:port/1`, `inet:sockname/1`, `inet:getstat/1,2`, `inet:info/1`,
//! default-composition controlling-process transfer, and owner-exit cleanup
//! are the datagram machinery already written for UDP. The selected
//! composition recognizes queued SCTP tuples in UDP transfer grammar but has
//! no direct `gen_sctp:controlling_process/2` producer. Only the wire format differs, and it
//! differs a lot. Every send may carry an `SCTP_SNDRCV` control message naming
//! the association and stream, and every receive returns either user data or --
//! with `MSG_NOTIFICATION` set -- an association notification *in place of*
//! data. [`crate::sctp_sys`] owns those syscalls.
//!
//! ## Associations
//!
//! An SCTP socket is one-to-many by default (`seqpacket`), carrying many
//! associations at once, each identified by an integer the kernel assigns.
//! DREAM does not keep its own association table: the kernel's identifiers are
//! the identifiers, reported through `#sctp_assoc_change{}` notifications and
//! echoed back in the `assoc_id` field of every send. That is exactly how OTP's
//! driver behaves, and it means an association that the kernel forgets cannot
//! linger in a DREAM-side table.
//!
//! ## `connect` and notifications
//!
//! `gen_sctp:connect/4,5` is blocking in OTP: it issues `connect(2)` and then
//! waits for the `comm_up` `#sctp_assoc_change{}` notification that carries the
//! new association's identifier. On a passive socket the connect trap reads
//! that notification directly. On an active socket the reader task owns the
//! descriptor, so the trap parks a *pending connect* the reader hands the
//! matching notification to instead of delivering it -- reproducing OTP's
//! `inet_sctp:connect_get_assoc/5`, which likewise consumes the message out of
//! the caller's mailbox.
//!
//! ## OTP BIF surface
//!
//! - `gen_sctp:open/0,1,2`, `close/1`, `listen/2`
//! - `gen_sctp:connect/3,4,5`, `connect_init/3,4,5`
//! - `gen_sctp:connectx_init/3,4,5`
//! - `gen_sctp:send/3,4`, `recv/1,2`
//! - `gen_sctp:eof/2`, `abort/2`
//! - `gen_sctp:controlling_process/2` (default composition), `error_string/1`
//!
//! `gen_sctp:connectx_init/3,4,5` initiates a multi-homed association using
//! `sctp_connectx(3)`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall,
    NativeCallInstallRejection, RegionSetIntegerSignMagnitude, RegionSetListVisit,
    RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermRef,
    TermRefListItem, TermRefWalkEvent,
};

use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
use dreamvm_resources::socket_delivery::{
    self, ActiveMode, SctpAddrState, SctpAssocState, SctpEvent, SctpMsgFlag, SctpPayload,
    SctpSndRcvInfo, SocketKind,
};
use dreamvm_term::Pid;

use dreamvm_term::{
    LexicalBoundedMapField, LexicalTermClass, RegionSetBoundedMapProjection,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};

use crate::resource::{DatagramSocket, Endpoint, SctpDescriptor};
use crate::sctp_sys as sys;

use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io_build};
use crate::udp::UdpSocketState;

// ---------------------------------------------------------------------------
// Small term helpers
// ---------------------------------------------------------------------------

fn io_reason_atom(error: &std::io::Error) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(crate::socket_nif::io_reason(error).as_bytes())
        .expect("POSIX reason is a valid atom")
}

enum SctpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
    AssocId(i32),
    Badarg,
    Recv {
        message: DecodedMessage,
        list_mode: bool,
    },
    Assoc(SctpEvent),
    Unexpected {
        message: DecodedMessage,
        list_mode: bool,
    },
}

fn build_sctp_trap_reply(
    reply: SctpTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match reply {
        SctpTrapReply::Atom(value) => builder.atom(value)?,
        SctpTrapReply::Error(reason) => crate::selected_build::error(builder, reason)?,
        SctpTrapReply::AssocId(assoc_id) => {
            let id = builder.small(i64::from(assoc_id as u32))?;
            crate::selected_build::ok_value(builder, id)?
        }
        SctpTrapReply::Badarg => {
            crate::selected_build::error(builder, erly_symbols::Atom::known("badarg"))?
        }
        SctpTrapReply::Recv { message, list_mode } => {
            let is_error =
                matches!(&message.payload, DecodedPayload::Event(event) if event.is_error());
            let inner = build_sctp_message(message, list_mode, builder)?;
            if is_error {
                crate::selected_build::error_value(builder, inner)?
            } else {
                crate::selected_build::ok_value(builder, inner)?
            }
        }
        SctpTrapReply::Assoc(event) => {
            let up = matches!(
                event,
                SctpEvent::AssocChange {
                    state: SctpAssocState::CommUp,
                    ..
                }
            );
            let event = crate::selected_build::sctp_event(builder, event)?;
            if up {
                crate::selected_build::ok_value(builder, event)?
            } else {
                crate::selected_build::error_value(builder, event)?
            }
        }
        SctpTrapReply::Unexpected { message, list_mode } => {
            let inner = build_sctp_message(message, list_mode, builder)?;
            crate::selected_build::error_value(builder, inner)?
        }
    };
    builder.select_result(result)
}

fn build_sctp_message<'build>(
    message: DecodedMessage,
    list_mode: bool,
    builder: &mut dreamvm_term::TermBuilder<'build>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut ancillary = Vec::with_capacity(message.ancillary.len());
    for info in message.ancillary {
        ancillary.push(crate::selected_build::sctp_info(builder, info)?);
    }
    let ancillary = crate::selected_build::list(builder, &ancillary)?;
    match message.payload {
        DecodedPayload::Data(data) => {
            let address = crate::selected_build::ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let data = crate::selected_build::bytes(builder, data, !list_mode)?;
            crate::selected_build::tuple(builder, &[address, port, ancillary, data])
        }
        DecodedPayload::Event(event) if event.is_error() => {
            let address = crate::udp::encode_udp_port_peer(&Endpoint::Inet(message.from));
            let address = crate::selected_build::charlist(builder, &address)?;
            let event = crate::selected_build::sctp_event(builder, event)?;
            crate::selected_build::tuple(builder, &[address, ancillary, event])
        }
        DecodedPayload::Event(event) => {
            let address = crate::selected_build::ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let event = crate::selected_build::sctp_event(builder, event)?;
            crate::selected_build::tuple(builder, &[address, port, ancillary, event])
        }
    }
}

fn native_sctp_atom<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: &'static str,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    builder.atom(erly_symbols::Atom::known(name))
}

fn native_sctp_message<'build>(
    message: DecodedMessage,
    list_mode: bool,
    builder: &mut NativeBuild<'_, 'build>,
) -> Result<(NativeBuilt<'build>, bool), RegionSetTermBuildRejection> {
    let is_error = matches!(&message.payload, DecodedPayload::Event(event) if event.is_error());
    let mut infos = Vec::new();
    infos
        .try_reserve_exact(message.ancillary.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for info in message.ancillary {
        infos.push(crate::selected_build::sctp_info(builder, info)?);
    }
    let ancillary = crate::selected_build::list(builder, &infos)?;
    let inner = match message.payload {
        DecodedPayload::Data(data) => {
            let address = crate::selected_build::ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let data = if list_mode {
                crate::selected_build::charlist(builder, &data)?
            } else {
                builder.binary(data)?
            };
            builder.tuple(&[address, port, ancillary, data])?
        }
        DecodedPayload::Event(event) if event.is_error() => {
            let bytes = crate::udp::encode_udp_port_peer(&Endpoint::Inet(message.from));
            let address = crate::selected_build::charlist(builder, &bytes)?;
            let event = crate::selected_build::sctp_event(builder, event)?;
            builder.tuple(&[address, ancillary, event])?
        }
        DecodedPayload::Event(event) => {
            let address = crate::selected_build::ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let event = crate::selected_build::sctp_event(builder, event)?;
            builder.tuple(&[address, port, ancillary, event])?
        }
    };
    Ok((inner, is_error))
}

fn build_sctp_native_recv(
    io: SelectedSctpRecvIo,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let result = match io {
        SelectedSctpRecvIo::Error(reason) => {
            let error = native_sctp_atom(builder, "error")?;
            let reason = builder.atom(reason)?;
            builder.tuple(&[error, reason])?
        }
        SelectedSctpRecvIo::Message { message, list_mode } => {
            let (inner, is_error) = native_sctp_message(message, list_mode, builder)?;
            let status = native_sctp_atom(builder, if is_error { "error" } else { "ok" })?;
            builder.tuple(&[status, inner])?
        }
    };
    builder.select(result)
}

fn build_sctp_native_connect(
    reply: SctpTrapReply,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let result = match reply {
        SctpTrapReply::Atom(atom) => builder.atom(atom)?,
        SctpTrapReply::AssocId(assoc_id) => {
            let ok = native_sctp_atom(builder, "ok")?;
            let id = builder.small(i64::from(assoc_id as u32))?;
            builder.tuple(&[ok, id])?
        }
        SctpTrapReply::Error(reason) => {
            let error = native_sctp_atom(builder, "error")?;
            let reason = builder.atom(reason)?;
            builder.tuple(&[error, reason])?
        }
        SctpTrapReply::Badarg => {
            let error = native_sctp_atom(builder, "error")?;
            let reason = native_sctp_atom(builder, "badarg")?;
            builder.tuple(&[error, reason])?
        }
        SctpTrapReply::Assoc(event) => {
            let status = native_sctp_atom(
                builder,
                if matches!(
                    &event,
                    SctpEvent::AssocChange {
                        state: SctpAssocState::CommUp,
                        ..
                    }
                ) {
                    "ok"
                } else {
                    "error"
                },
            )?;
            let event = crate::selected_build::sctp_event(builder, event)?;
            builder.tuple(&[status, event])?
        }
        SctpTrapReply::Unexpected { message, list_mode } => {
            let (message, _) = native_sctp_message(message, list_mode, builder)?;
            let error = native_sctp_atom(builder, "error")?;
            builder.tuple(&[error, message])?
        }
        SctpTrapReply::Recv { message, list_mode } => {
            let (message, is_error) = native_sctp_message(message, list_mode, builder)?;
            let status = native_sctp_atom(builder, if is_error { "error" } else { "ok" })?;
            builder.tuple(&[status, message])?
        }
    };
    builder.select(result)
}

// ---------------------------------------------------------------------------
// Socket type
// ---------------------------------------------------------------------------

/// `{type, seqpacket | stream}` -- one-to-many or one-to-one style.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SctpType {
    /// The default: one socket carries many associations.
    SeqPacket,
    /// One socket carries exactly one association.
    Stream,
}

impl SctpType {
    fn socket2(self) -> socket2::Type {
        match self {
            SctpType::SeqPacket => socket2::Type::SEQPACKET,
            SctpType::Stream => socket2::Type::STREAM,
        }
    }
}

// ---------------------------------------------------------------------------
// Registry access
// ---------------------------------------------------------------------------

/// Resolve a resource reference to a live SCTP socket.
///
/// Shares the `gen_udp` registry, so this also filters out the UDP and
/// Unix-domain datagram sockets that live there.
pub(crate) fn lookup_sctp(rref: &dreamvm_term::ResourceRef) -> Option<Resource<UdpSocketState>> {
    let res = crate::udp::lookup_udp(rref)?;
    let is_sctp = res
        .with_value(|us| matches!(&*us.inner().sock_handle, DatagramSocket::Sctp(_)))
        .unwrap_or(false);
    is_sctp.then_some(res)
}

/// Whether `rref` names a live SCTP socket. Used by the shared `inet:setopts` /
/// `inet:getopts` paths to route the `sctp_*` option family.
pub(crate) fn is_live_sctp_socket(rref: &dreamvm_term::ResourceRef) -> bool {
    lookup_sctp(rref).is_some()
}

/// The `AsyncFd`-wrapped descriptor behind a live SCTP socket.
fn descriptor(res: &Resource<UdpSocketState>) -> Option<Arc<DatagramSocket>> {
    res.with_value(|us| us.inner().sock_handle.clone()).ok()
}

/// Run `f` against the live descriptor behind an SCTP socket reference.
///
/// `None` when the reference is not a live SCTP socket, which is how the shared
/// `inet:setopts` / `inet:getopts` paths decide whether to route an `sctp_*`
/// name here at all.
pub(crate) fn with_sctp_socket<R>(
    rref: &dreamvm_term::ResourceRef,
    f: impl FnOnce(&socket2::Socket) -> R,
) -> Option<R> {
    let socket = descriptor(&lookup_sctp(rref)?)?;
    Some(f(as_sctp(&socket)?.socket()))
}

fn as_sctp(socket: &DatagramSocket) -> Option<&SctpDescriptor> {
    match socket {
        DatagramSocket::Sctp(descriptor) => Some(descriptor),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Open options
// ---------------------------------------------------------------------------

/// The `#sctp_opts{}` fold, in DREAM's shape.
///
/// OTP: `inet:sctp_options/2` over `inet_int.hrl`'s `#sctp_opts{}` record. The
/// defaults below are that record's: `seqpacket`, `{mode, binary}`,
/// `{buffer, 65536}`, the default `sctp_events` subscription, and -- because
/// `#sctp_opts.opts` carries no `{active, _}` -- a passive socket.
struct OpenOpts {
    bind: IpAddr,
    port: u16,
    inet6: bool,
    sock_type: SctpType,
    binary_mode: bool,
    active: ActiveMode,
    active_notify_passive: bool,
    buffer: Option<u32>,
    recbuf: Option<usize>,
    sndbuf: Option<usize>,
    priority: Option<i32>,
    tos: Option<u32>,
    ttl: Option<u32>,
    dontroute: Option<bool>,
    reuseaddr: Option<bool>,
    linger: Option<(bool, u32)>,
    ipv6_v6only: Option<bool>,

    sctp_opts: Vec<crate::sctp_opts::SelectedOpenOption>,
}

impl Default for OpenOpts {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            inet6: false,
            sock_type: SctpType::SeqPacket,
            binary_mode: true,
            active: ActiveMode::Passive,
            active_notify_passive: false,
            buffer: None,
            recbuf: None,
            sndbuf: None,
            priority: None,
            tos: None,
            ttl: None,
            dontroute: None,
            reuseaddr: None,
            linger: None,
            ipv6_v6only: None,
            sctp_opts: Vec::new(),
        }
    }
}

/// Generic inet option names `inet:sctp_options/0` accepts but DREAM applies
/// only as stored soft state (they have no kernel write on an SCTP descriptor
/// or no DREAM-modelled behaviour).
const ACCEPTED_SOFT_NAMES: &[&str] = &[
    "debug",
    "high_msgq_watermark",
    "low_msgq_watermark",
    "non_block_send",
    "recvtos",
    "recvtclass",
    "recvttl",
    "tclass",
    "reuseport",
    "reuseport_lb",
    "exclusiveaddruse",
    "bind_to_device",
    "netns",
];

fn selected_projection<T>(
    value: Result<T, RegionSetTermProjectionRejection>,
) -> Result<T, ExceptionSpec> {
    value.map_err(|failure| match failure {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    })
}

fn selected_field<T>(
    term: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<T, ExceptionSpec>,
) -> Result<T, ExceptionSpec> {
    selected_projection(term.with_tuple_element(index, read))?.ok_or(ExceptionSpec::Badarg)?
}

fn selected_atom(term: TermRef<'_>) -> Result<erly_symbols::Atom, ExceptionSpec> {
    selected_projection(term.as_atom())?.ok_or(ExceptionSpec::Badarg)
}

fn selected_bool(term: TermRef<'_>) -> Result<bool, ExceptionSpec> {
    match selected_atom(term)?.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn selected_small(term: TermRef<'_>) -> Result<i64, ExceptionSpec> {
    term.as_small().ok_or(ExceptionSpec::Badarg)
}

fn selected_port(term: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    u16::try_from(selected_small(term)?).map_err(|_| ExceptionSpec::Badarg)
}

fn selected_ip_bytes(term: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    if let Some(bytes) = selected_projection(term.as_binary_bytes())? {
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    let mut failure = None;
    let visit = selected_projection(term.visit_list(65_536, |item| {
        let TermRefListItem::Element(item) = item else {
            failure = Some(ExceptionSpec::Badarg);
            return false;
        };
        match item.as_small().and_then(|number| u8::try_from(number).ok()) {
            Some(byte) if bytes.try_reserve(1).is_ok() => bytes.push(byte),
            Some(_) => failure = Some(ExceptionSpec::SystemLimit),
            None => failure = Some(ExceptionSpec::Badarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        RegionSetListVisit::Proper { .. } => Ok(bytes),
        RegionSetListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn selected_ip(term: TermRef<'_>) -> Result<IpAddr, ExceptionSpec> {
    if let Some(atom) = selected_projection(term.as_atom())? {
        return match atom.as_str() {
            "any" => Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            "loopback" => Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            name => name.parse().map_err(|_| ExceptionSpec::Badarg),
        };
    }
    match selected_projection(term.tuple_arity())? {
        Some(4) => {
            let mut octets = [0_u8; 4];
            for (index, octet) in octets.iter_mut().enumerate() {
                *octet = u8::try_from(selected_field(term, index, selected_small)?)
                    .map_err(|_| ExceptionSpec::Badarg)?;
            }
            Ok(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        Some(8) => {
            let mut segments = [0_u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                *segment = u16::try_from(selected_field(term, index, selected_small)?)
                    .map_err(|_| ExceptionSpec::Badarg)?;
            }
            Ok(IpAddr::V6(Ipv6Addr::from(segments)))
        }
        Some(_) => Err(ExceptionSpec::Badarg),
        None => {
            let bytes = selected_ip_bytes(term)?;
            let name = std::str::from_utf8(&bytes).map_err(|_| ExceptionSpec::Badarg)?;
            name.parse().map_err(|_| ExceptionSpec::Badarg)
        }
    }
}

fn selected_active(term: TermRef<'_>) -> Result<(ActiveMode, bool), ExceptionSpec> {
    if let Some(atom) = selected_projection(term.as_atom())? {
        return match atom.as_str() {
            "true" => Ok((ActiveMode::True, false)),
            "false" => Ok((ActiveMode::Passive, false)),
            "once" => Ok((ActiveMode::Once, false)),
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    match term.as_small() {
        Some(-32768..=0) => Ok((ActiveMode::Passive, true)),
        Some(value @ 1..=32767) => Ok((ActiveMode::Multi(value as u32), false)),
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn selected_open_option(option: TermRef<'_>, opts: &mut OpenOpts) -> Result<(), ExceptionSpec> {
    if let Some(atom) = selected_projection(option.as_atom())? {
        return match atom.as_str() {
            "inet" => Ok(()),
            "inet6" => {
                opts.inet6 = true;
                Ok(())
            }
            "binary" => {
                opts.binary_mode = true;
                Ok(())
            }
            "list" => {
                opts.binary_mode = false;
                Ok(())
            }
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    if selected_projection(option.tuple_arity())? != Some(2) {
        return Err(ExceptionSpec::Badarg);
    }
    let name = selected_field(option, 0, selected_atom)?;
    selected_field(option, 1, |value| {
        match name.as_str() {
            "ip" | "ifaddr" => opts.bind = selected_ip(value)?,
            "port" => opts.port = selected_port(value)?,
            "type" => {
                opts.sock_type = match selected_atom(value)?.as_str() {
                    "seqpacket" => SctpType::SeqPacket,
                    "stream" => SctpType::Stream,
                    _ => return Err(ExceptionSpec::Badarg),
                }
            }
            "mode" => {
                opts.binary_mode = match selected_atom(value)?.as_str() {
                    "binary" => true,
                    "list" => false,
                    _ => return Err(ExceptionSpec::Badarg),
                }
            }
            "active" => {
                let (active, notify) = selected_active(value)?;
                opts.active = active;
                opts.active_notify_passive = notify;
            }
            "buffer" => {
                opts.buffer = Some(
                    u32::try_from(selected_small(value)?)
                        .ok()
                        .filter(|size| *size > 0)
                        .ok_or(ExceptionSpec::Badarg)?,
                )
            }
            "recbuf" => {
                opts.recbuf = Some(
                    usize::try_from(selected_small(value)?)
                        .ok()
                        .filter(|size| *size > 0)
                        .ok_or(ExceptionSpec::Badarg)?,
                )
            }
            "sndbuf" => {
                opts.sndbuf = Some(
                    usize::try_from(selected_small(value)?)
                        .ok()
                        .filter(|size| *size > 0)
                        .ok_or(ExceptionSpec::Badarg)?,
                )
            }
            "priority" => {
                opts.priority =
                    Some(i32::try_from(selected_small(value)?).map_err(|_| ExceptionSpec::Badarg)?)
            }
            "tos" => {
                opts.tos = Some(u32::from(
                    u8::try_from(selected_small(value)?).map_err(|_| ExceptionSpec::Badarg)?,
                ))
            }
            "ttl" => {
                opts.ttl = Some(u32::from(
                    u8::try_from(selected_small(value)?).map_err(|_| ExceptionSpec::Badarg)?,
                ))
            }
            "dontroute" => opts.dontroute = Some(selected_bool(value)?),
            "reuseaddr" => opts.reuseaddr = Some(selected_bool(value)?),
            "ipv6_v6only" => opts.ipv6_v6only = Some(selected_bool(value)?),
            "linger" => {
                if selected_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::Badarg);
                }
                let on = selected_field(value, 0, selected_bool)?;
                let seconds = u32::try_from(selected_field(value, 1, selected_small)?)
                    .map_err(|_| ExceptionSpec::Badarg)?;
                opts.linger = Some((on, seconds));
            }
            name if name.starts_with("sctp_") => {
                let ready = crate::sctp_opts::selected_open_option(name, value)?;
                opts.sctp_opts
                    .try_reserve(1)
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                opts.sctp_opts.push(ready);
            }
            name if ACCEPTED_SOFT_NAMES.contains(&name) => {}
            _ => return Err(ExceptionSpec::Badarg),
        }
        Ok(())
    })?;
    Ok(())
}

fn selected_open_options(term: TermRef<'_>, opts: &mut OpenOpts) -> Result<(), ExceptionSpec> {
    let mut failure = None;
    let visit = selected_projection(term.visit_list(65_536, |item| {
        match item {
            TermRefListItem::Element(option) => {
                if let Err(error) = selected_open_option(option, opts) {
                    failure = Some(error);
                }
            }
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::Badarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        RegionSetListVisit::Proper { .. } => Ok(()),
        RegionSetListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// Decode the record fields used by both selected open-time SCTP options and
/// the later send producer, without retaining any resident root.
pub(crate) fn selected_sndrcvinfo(term: TermRef<'_>) -> Result<sys::SndRcvInfo, ExceptionSpec> {
    if selected_projection(term.tuple_arity())? != Some(10)
        || selected_field(term, 0, selected_atom)?.as_str() != "sctp_sndrcvinfo"
    {
        return Err(ExceptionSpec::Badarg);
    }
    let number = |index| {
        selected_field(term, index, |value| {
            if value.is_nil()
                || selected_projection(value.as_atom())?
                    .as_ref()
                    .is_some_and(|name| name.as_str() == "undefined")
            {
                Ok(0)
            } else {
                u64::try_from(selected_small(value)?).map_err(|_| ExceptionSpec::Badarg)
            }
        })
    };
    let flags = selected_field(term, 3, |value| {
        if value.is_nil()
            || selected_projection(value.as_atom())?
                .as_ref()
                .is_some_and(|name| name.as_str() == "undefined")
        {
            return Ok(0_u16);
        }
        let mut flags = 0_u16;
        let mut failure = None;
        let visit = selected_projection(value.visit_list(65_536, |item| {
            let name = match item {
                TermRefListItem::Element(value) => selected_atom(value),
                TermRefListItem::ImproperTail(_) => Err(ExceptionSpec::Badarg),
            };
            match name {
                Ok(name) => {
                    flags |= match name.as_str() {
                        "unordered" => sys::SCTP_UNORDERED,
                        "addr_over" => sys::SCTP_ADDR_OVER,
                        "abort" => sys::SCTP_ABORT,
                        "eof" => sys::SCTP_EOF,
                        _ => {
                            failure = Some(ExceptionSpec::Badarg);
                            0
                        }
                    }
                }
                Err(error) => failure = Some(error),
            }
            failure.is_none()
        }))?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            RegionSetListVisit::Proper { .. } => Ok(flags),
            RegionSetListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
            _ => Err(ExceptionSpec::Badarg),
        }
    })?;
    Ok(sys::SndRcvInfo {
        stream: u16::try_from(number(1)?).map_err(|_| ExceptionSpec::Badarg)?,
        ssn: u16::try_from(number(2)?).map_err(|_| ExceptionSpec::Badarg)?,
        flags,
        pad: 0,
        ppid: u32::try_from(number(4)?)
            .map_err(|_| ExceptionSpec::Badarg)?
            .to_be(),
        context: u32::try_from(number(5)?).map_err(|_| ExceptionSpec::Badarg)?,
        timetolive: u32::try_from(number(6)?).map_err(|_| ExceptionSpec::Badarg)?,
        tsn: 0,
        cumtsn: 0,
        assoc_id: u32::try_from(number(9)?).map_err(|_| ExceptionSpec::Badarg)? as i32,
    })
}

enum SelectedSctpInfoFailure {
    Exception(ExceptionSpec),
    RecordField(usize),
}

fn selected_sctp_info_field<T>(
    record: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<T, SelectedSctpInfoFailure>,
) -> Result<T, SelectedSctpInfoFailure> {
    selected_projection(record.with_tuple_element(index, read))
        .map_err(SelectedSctpInfoFailure::Exception)?
        .ok_or(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarg))?
}

fn selected_sctp_is_undefined(value: TermRef<'_>) -> Result<bool, SelectedSctpInfoFailure> {
    Ok(selected_projection(value.as_atom())
        .map_err(SelectedSctpInfoFailure::Exception)?
        .as_ref()
        .is_some_and(|atom| atom.as_str() == "undefined"))
}

fn selected_sctp_uint_field(
    value: TermRef<'_>,
    bits: u32,
    field: usize,
) -> Result<u64, SelectedSctpInfoFailure> {
    if selected_sctp_is_undefined(value)? {
        return Ok(0);
    }
    if selected_projection(value.class()).map_err(SelectedSctpInfoFailure::Exception)?
        != dreamvm_term::LexicalTermClass::Integer
    {
        // prim_inet:type_value_2(uintN, X) evaluates X band Mask.
        return Err(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarith));
    }
    match value.as_small() {
        Some(number) if number >= 0 && (number as u64) <= ((1_u64 << bits) - 1) => {
            Ok(number as u64)
        }
        _ => Err(SelectedSctpInfoFailure::RecordField(field)),
    }
}

fn selected_sctp_ignored_field(
    value: TermRef<'_>,
    field: usize,
) -> Result<(), SelectedSctpInfoFailure> {
    if selected_sctp_is_undefined(value)? {
        Ok(())
    } else {
        Err(SelectedSctpInfoFailure::RecordField(field))
    }
}

fn selected_sctp_flags_field(value: TermRef<'_>) -> Result<u16, SelectedSctpInfoFailure> {
    if selected_sctp_is_undefined(value)? {
        return Ok(0);
    }
    let mut flags = 0_u16;
    let mut invalid = false;
    let mut projection_failure = None;
    let visit = selected_projection(value.visit_list(65_536, |item| match item {
        TermRefListItem::Element(flag) => {
            let valid = match selected_projection(flag.as_atom()) {
                Ok(Some(atom)) => match atom.as_str() {
                    "unordered" => {
                        flags |= sys::SCTP_UNORDERED;
                        true
                    }
                    "addr_over" => {
                        flags |= sys::SCTP_ADDR_OVER;
                        true
                    }
                    "abort" => {
                        flags |= sys::SCTP_ABORT;
                        true
                    }
                    "eof" => {
                        flags |= sys::SCTP_EOF;
                        true
                    }
                    _ => false,
                },
                Ok(None) => false,
                Err(exception) => {
                    projection_failure = Some(exception);
                    false
                }
            };
            invalid = !valid;
            valid
        }
        TermRefListItem::ImproperTail(_) => false,
    }))
    .map_err(SelectedSctpInfoFailure::Exception)?;
    if let Some(exception) = projection_failure {
        return Err(SelectedSctpInfoFailure::Exception(exception));
    }
    if invalid {
        return Err(SelectedSctpInfoFailure::RecordField(4));
    }
    match visit {
        RegionSetListVisit::Proper { .. } => Ok(flags),
        RegionSetListVisit::Limit { .. } => Err(SelectedSctpInfoFailure::Exception(
            ExceptionSpec::SystemLimit,
        )),
        _ => Err(SelectedSctpInfoFailure::Exception(
            ExceptionSpec::FunctionClause,
        )),
    }
}

/// Validate the selected send record in prim_inet:type_value_record order.
/// Fields ignored by the kernel encoder still require literal undefined.
fn selected_sctp_send_info(
    record: TermRef<'_>,
) -> Result<sys::SndRcvInfo, SelectedSctpInfoFailure> {
    if selected_projection(record.tuple_arity()).map_err(SelectedSctpInfoFailure::Exception)?
        != Some(10)
    {
        return Err(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarg));
    }
    let tag = selected_sctp_info_field(record, 0, |value| {
        selected_projection(value.as_atom())
            .map_err(SelectedSctpInfoFailure::Exception)?
            .ok_or(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarg))
    })?;
    if tag.as_str() != "sctp_sndrcvinfo" {
        return Err(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarg));
    }
    let stream =
        selected_sctp_info_field(record, 1, |value| selected_sctp_uint_field(value, 16, 2))? as u16;
    selected_sctp_info_field(record, 2, |value| selected_sctp_ignored_field(value, 3))?;
    let flags = selected_sctp_info_field(record, 3, selected_sctp_flags_field)?;
    let ppid =
        (selected_sctp_info_field(record, 4, |value| selected_sctp_uint_field(value, 32, 5))?
            as u32)
            .to_be();
    let context =
        selected_sctp_info_field(record, 5, |value| selected_sctp_uint_field(value, 32, 6))? as u32;
    let timetolive =
        selected_sctp_info_field(record, 6, |value| selected_sctp_uint_field(value, 32, 7))? as u32;
    selected_sctp_info_field(record, 7, |value| selected_sctp_ignored_field(value, 8))?;
    selected_sctp_info_field(record, 8, |value| selected_sctp_ignored_field(value, 9))?;
    let assoc_id = selected_sctp_info_field(record, 9, |value| {
        selected_sctp_uint_field(value, 32, 10)
    })? as u32 as i32;

    Ok(sys::SndRcvInfo {
        stream,
        ssn: 0,
        flags,
        pad: 0,
        ppid,
        context,
        timetolive,
        tsn: 0,
        cumtsn: 0,
        assoc_id,
    })
}

/// Collect iodata under the lexical argument root before admitting a host
/// send. The owner walker is iterative, accepts binary improper tails, and
/// refuses cycles without retaining a resident word in the async task.
fn selected_sctp_iodata(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let walk = selected_projection(value.walk_selected(|event| match event {
        TermRefWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
        TermRefWalkEvent::Enter { edge, value } => {
            let step = match value.class() {
                Ok(dreamvm_term::LexicalTermClass::Nil) => Ok(RegionSetTermWalkControl::Skip),
                Ok(dreamvm_term::LexicalTermClass::ListCell) => {
                    Ok(RegionSetTermWalkControl::ListCell)
                }
                Ok(dreamvm_term::LexicalTermClass::Integer)
                    if matches!(edge, RegionSetTermWalkEdge::ListHead) =>
                {
                    match value
                        .as_small()
                        .and_then(|number| u8::try_from(number).ok())
                    {
                        Some(byte) => bytes
                            .try_reserve(1)
                            .map_err(|_| ExceptionSpec::SystemLimit)
                            .map(|()| {
                                bytes.push(byte);
                                RegionSetTermWalkControl::Skip
                            }),
                        None => Err(ExceptionSpec::Badarg),
                    }
                }
                Ok(dreamvm_term::LexicalTermClass::Binary { .. }) => {
                    let copied = selected_projection(value.with_binary_bytes(|source| {
                        bytes
                            .try_reserve(source.len())
                            .map_err(|_| ExceptionSpec::SystemLimit)?;
                        bytes.extend_from_slice(source);
                        Ok::<(), ExceptionSpec>(())
                    }));
                    copied.and_then(|copied| {
                        copied
                            .ok_or(ExceptionSpec::Badarg)?
                            .map(|()| RegionSetTermWalkControl::Skip)
                    })
                }
                Ok(_) => Err(ExceptionSpec::Badarg),
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    Err(ExceptionSpec::SystemLimit)
                }
                Err(_) => Err(ExceptionSpec::RustPanic),
            };
            match step {
                Ok(control) => control,
                Err(error) => {
                    failure = Some(error);
                    RegionSetTermWalkControl::Stop
                }
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        RegionSetTermWalkVisit::Complete { .. } => Ok(bytes),
        RegionSetTermWalkVisit::Cycle { .. } | RegionSetTermWalkVisit::Stopped { .. } => {
            Err(ExceptionSpec::Badarg)
        }
    }
}

fn selected_sctp_assoc_id(assoc: TermRef<'_>, allow_integer: bool) -> Result<i32, ExceptionSpec> {
    if allow_integer && let Some(number) = assoc.as_small() {
        return i32::try_from(number).map_err(|_| ExceptionSpec::Badarg);
    }
    if selected_projection(assoc.tuple_arity())? != Some(6)
        || selected_field(assoc, 0, selected_atom)?.as_str() != "sctp_assoc_change"
    {
        return Err(ExceptionSpec::Badarg);
    }
    i32::try_from(selected_field(assoc, 5, selected_small)?).map_err(|_| ExceptionSpec::Badarg)
}

// ---------------------------------------------------------------------------
// gen_sctp:open/0,1,2
// ---------------------------------------------------------------------------

/// `?SCTP_DEF_BUFSZ` -- the `{buffer, _}` an SCTP open starts with.
///
/// OTP: `lib/kernel/src/inet_int.hrl` `#sctp_opts.opts`.
const SCTP_DEFAULT_BUFFER: u32 = 65536;

/// The default `sctp_events` subscription OTP applies at open.
///
/// OTP: `prim_inet:type_opt_1(sctp_events)` supplies these defaults when
/// `#sctp_opts.opts` carries the `{sctp_events, undefined}` placeholder.
fn default_event_subscribe() -> sys::EventSubscribe {
    sys::EventSubscribe {
        data_io: 1,
        association: 1,
        address: 1,
        send_failure: 1,
        peer_error: 1,
        shutdown: 1,
        partial_delivery: 1,
        adaptation_layer: 0,
    }
}

/// Private descriptor and delivery receipt until `{ok, Socket}` is installed.
/// Dropping a failed selected terminal closes the socket and retracts the
/// private delivery without exposing a live ResourceRef in the UDP registry.
struct PreparedSelectedSctpOpen {
    resource: Option<Resource<UdpSocketState>>,
    socket: dreamvm_term::ResourceRef,
    delivery: Option<u64>,
    owner: Option<Pid>,
    active: ActiveMode,
    notify_passive: bool,
    registry: Arc<SocketDeliveryRegistry>,
    handle: tokio::runtime::Handle,
}

impl PreparedSelectedSctpOpen {
    fn commit(mut self) {
        let resource = self.resource.take().expect("one SCTP open publishes once");
        let mut reader = None;
        if let (Some(delivery), Some(owner)) = (self.delivery, self.owner.clone()) {
            let inner = resource
                .with_value(|state| state.clone_inner())
                .expect("fresh selected SCTP resource is open");
            // The resource is still private. A close after registry insertion
            // must see the delivery ID, and no reader may publish a message
            // before the resource itself is visible.
            resource
                .with_value(|state| state.set_delivery_id(delivery))
                .expect("fresh selected SCTP resource is open");
            let (tx, rx) = std::sync::mpsc::channel();
            if !self.registry.arm(delivery, self.active, owner, Some(rx)) {
                // The owning process can exit between private registration
                // and terminal commit. Drop retracts the private delivery and
                // descriptor; no resource is published for a dead owner.
                return;
            }
            inner.arm_budget(self.active);
            reader = Some((inner, tx, delivery));
        }
        crate::udp::publish_selected_sctp_resource(resource);
        self.delivery.take();
        if let Some((inner, tx, delivery)) = reader {
            spawn_sctp_reader(
                inner,
                tx,
                Arc::clone(&self.registry),
                delivery,
                &self.handle,
            );
        }
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            self.registry
                .notify_passive(owner, self.socket.clone(), SocketKind::Sctp);
        }
    }
}

impl Drop for PreparedSelectedSctpOpen {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            self.registry.deregister(delivery);
        }
    }
}

enum SelectedSctpOpenResult {
    Ready(PreparedSelectedSctpOpen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

fn prepare_selected_sctp_open(
    opts: OpenOpts,
    handle: tokio::runtime::Handle,
) -> SelectedSctpOpenResult {
    let bind_ip = if opts.inet6 && opts.bind == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else {
        opts.bind
    };
    let domain = match bind_ip {
        IpAddr::V4(_) => socket2::Domain::IPV4,
        IpAddr::V6(_) => socket2::Domain::IPV6,
    };
    let socket = match socket2::Socket::new(
        domain,
        opts.sock_type.socket2(),
        Some(socket2::Protocol::from(sys::IPPROTO_SCTP)),
    ) {
        Ok(socket) => socket,
        Err(error) => return SelectedSctpOpenResult::Error(io_reason_atom(&error)),
    };
    if let Err(error) = apply_open_kernel_opts(&socket, &opts) {
        return SelectedSctpOpenResult::Error(io_reason_atom(&error));
    }
    if let Err(error) = sys::set_opt(&socket, sys::SCTP_EVENTS, &default_event_subscribe()) {
        return SelectedSctpOpenResult::Error(io_reason_atom(&error));
    }
    for option in &opts.sctp_opts {
        if let Err(error) = crate::sctp_opts::apply_selected_open_option(&socket, option) {
            return SelectedSctpOpenResult::Error(io_reason_atom(&error));
        }
    }
    if let Err(error) = socket.bind(&SocketAddr::new(bind_ip, opts.port).into()) {
        return SelectedSctpOpenResult::Error(io_reason_atom(&error));
    }
    if let Err(error) = socket.set_nonblocking(true) {
        return SelectedSctpOpenResult::Error(io_reason_atom(&error));
    }
    let descriptor = match tokio::io::unix::AsyncFd::new(socket) {
        Ok(io) => SctpDescriptor::new(io),
        Err(error) => return SelectedSctpOpenResult::Error(io_reason_atom(&error)),
    };
    let owner = async_bif::owning_pid_attribution();
    let state = UdpSocketState::with_mode(
        DatagramSocket::Sctp(descriptor),
        owner.clone(),
        opts.binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.update_soft_opts(|soft| {
        soft.buffer = opts.buffer.unwrap_or(SCTP_DEFAULT_BUFFER);
        if let Some(priority) = opts.priority {
            soft.priority = priority;
            soft.priority_explicit = true;
        }
    });
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    let registry = socket_delivery::current_or_fallback();
    let delivery = if opts.active.is_active()
        && let Some(owner) = owner.clone()
    {
        match registry.register(owner, socket.clone(), SocketKind::Sctp) {
            Some(delivery) => Some(delivery),
            None => return SelectedSctpOpenResult::Raise(ExceptionSpec::Badarg),
        }
    } else {
        None
    };
    SelectedSctpOpenResult::Ready(PreparedSelectedSctpOpen {
        resource: Some(resource),
        socket,
        delivery,
        owner,
        active: opts.active,
        notify_passive: opts.active_notify_passive,
        registry,
        handle,
    })
}

fn selected_open_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected SCTP open installs one terminal")
}

fn selected_open_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    opts: OpenOpts,
    handle: tokio::runtime::Handle,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match prepare_selected_sctp_open(opts, handle) {
        SelectedSctpOpenResult::Raise(exception) => selected_open_raise(call, exception),
        SelectedSctpOpenResult::Error(reason) => call
            .return_built(args, &[], move |builder| {
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let reason = builder.atom(reason)?;
                let result = builder.tuple(&[error, reason])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_open_raise(call, selected_sctp_error_install_failure(failure))
            }),
        SelectedSctpOpenResult::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_open_raise(call, selected_sctp_error_install_failure(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                prepared.commit();
            }
            outcome
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 0, cost = 20)]
pub fn bif_sctp_open_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_open_raise(call, ExceptionSpec::NoRuntime),
    };
    selected_open_terminal(call, args, OpenOpts::default(), handle)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 1, cost = 20)]
pub fn bif_sctp_open_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_open_raise(call, ExceptionSpec::NoRuntime),
    };
    let opts = match args.with_term_ref(0, |value| {
        let mut opts = OpenOpts::default();
        if value.as_small().is_some() {
            opts.port = selected_port(value)?;
        } else {
            selected_open_options(value, &mut opts)?;
        }
        Ok(opts)
    }) {
        Ok(Ok(opts)) => opts,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    selected_open_terminal(call, args, opts, handle)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 2, cost = 20)]
pub fn bif_sctp_open_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_open_raise(call, ExceptionSpec::NoRuntime),
    };
    let port = match args.with_term_ref(0, selected_port) {
        Ok(Ok(port)) => port,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let opts = match args.with_term_ref(1, |value| {
        let mut opts = OpenOpts {
            port,
            ..OpenOpts::default()
        };
        selected_open_options(value, &mut opts)?;
        Ok(opts)
    }) {
        Ok(Ok(opts)) => opts,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    selected_open_terminal(call, args, opts, handle)
}

/// Apply the `SOL_SOCKET` / `IPPROTO_IP` open options an SCTP descriptor shares
/// with every other classic socket.
fn apply_open_kernel_opts(socket: &socket2::Socket, o: &OpenOpts) -> std::io::Result<()> {
    if let Some(size) = o.recbuf {
        socket.set_recv_buffer_size(size)?;
    }
    if let Some(size) = o.sndbuf {
        socket.set_send_buffer_size(size)?;
    }
    if let Some(value) = o.reuseaddr {
        socket.set_reuse_address(value)?;
    }
    if let Some(value) = o.dontroute {
        crate::raw_sockopt::raw_setsockopt(
            socket,
            libc::SOL_SOCKET,
            libc::SO_DONTROUTE,
            &i32::from(value).to_ne_bytes(),
        )?;
    }
    if let Some((on, seconds)) = o.linger {
        socket.set_linger(on.then(|| Duration::from_secs(seconds as u64)))?;
    }
    if let Some(priority) = o.priority {
        crate::resource::socket_set_priority(socket, priority)?;
    }
    if let Some(value) = o.ipv6_v6only {
        socket.set_only_v6(value)?;
    }
    if let Some(tos) = o.tos {
        crate::raw_sockopt::raw_setsockopt(
            socket,
            libc::IPPROTO_IP,
            libc::IP_TOS,
            &(tos as i32).to_ne_bytes(),
        )?;
    }
    if let Some(ttl) = o.ttl {
        socket.set_ttl(ttl)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// gen_sctp:close/1
// ---------------------------------------------------------------------------

fn selected_sctp_resource(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<dreamvm_term::ResourceRef, ExceptionSpec> {
    match args.with_term_ref(ordinal, |term| term.retain_resource()) {
        Ok(Ok(Some(resource))) => Ok(resource),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// Retire a published SCTP descriptor, delivery, and socket monitor only
/// after the selected ok terminal is installed. A stale resource is
/// idempotent, matching the already-closed branch.

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "close", arity = 1, cost = 5)]
pub fn bif_sctp_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_open_raise(call, ExceptionSpec::RustPanic);
    };
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_open_raise(call, selected_sctp_error_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        crate::udp::close_selected_udp_resource(&resource, &monitors);
    }
    outcome
}

// ---------------------------------------------------------------------------
// gen_sctp:listen/2
// ---------------------------------------------------------------------------

fn selected_sctp_backlog(flag: TermRef<'_>) -> Result<i32, ExceptionSpec> {
    if let Some(name) = selected_projection(flag.as_atom())? {
        return match name.as_str() {
            "true" => Ok(5),
            "false" => Ok(0),
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    i32::try_from(selected_small(flag)?).map_err(|_| ExceptionSpec::Badarg)
}

fn selected_sctp_listen_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(erly_symbols::Atom::known("error"))?;
        let reason = builder.atom(reason)?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_open_raise(call, selected_sctp_error_install_failure(failure))
    })
}

/// Keep the descriptor rooted by the resource reference while the kernel
/// changes its listening state. A refused success terminal closes the socket,
/// since the kernel has no operation that reverses listen.

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "listen", arity = 2, cost = 20)]
pub fn bif_sctp_listen_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let backlog = match args.with_term_ref(1, selected_sctp_backlog) {
        Ok(Ok(backlog)) => backlog,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let Some(descriptor) = descriptor(&socket) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let Some(descriptor) = as_sctp(&descriptor) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    };
    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_open_raise(call, ExceptionSpec::RustPanic);
    };
    if let Err(error) = socket2::SockRef::from(descriptor.socket()).listen(backlog) {
        return selected_sctp_listen_error(call, args, io_reason_atom(&error));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            crate::udp::close_selected_udp_resource(&resource, &monitors);
            return selected_open_raise(call, selected_sctp_error_install_failure(failure));
        }
    };
    if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        crate::udp::close_selected_udp_resource(&resource, &monitors);
    }
    outcome
}

// ---------------------------------------------------------------------------
// Notification decoding
// ---------------------------------------------------------------------------

fn assoc_state(raw: u16) -> SctpAssocState {
    match raw {
        0 => SctpAssocState::CommUp,
        1 => SctpAssocState::CommLost,
        2 => SctpAssocState::Restart,
        3 => SctpAssocState::ShutdownComp,
        _ => SctpAssocState::CantAssoc,
    }
}

fn addr_state(raw: i32) -> SctpAddrState {
    match raw {
        0 => SctpAddrState::Available,
        1 => SctpAddrState::Unreachable,
        2 => SctpAddrState::Removed,
        3 => SctpAddrState::Added,
        4 => SctpAddrState::MadePrim,
        _ => SctpAddrState::Confirmed,
    }
}

/// Convert one kernel `sctp_sndrcvinfo` into the delivery model.
///
/// `ppid` is converted out of network order, matching the driver's
/// `sock_ntohl(sri->sinfo_ppid)`.
pub(crate) fn sndrcvinfo_model(info: &sys::SndRcvInfo) -> SctpSndRcvInfo {
    let mut flags = Vec::new();
    for (bit, flag) in [
        (sys::SCTP_UNORDERED, SctpMsgFlag::Unordered),
        (sys::SCTP_ADDR_OVER, SctpMsgFlag::AddrOver),
        (sys::SCTP_ABORT, SctpMsgFlag::Abort),
        (sys::SCTP_EOF, SctpMsgFlag::Eof),
    ] {
        if info.flags & bit != 0 {
            flags.push(flag);
        }
    }
    SctpSndRcvInfo {
        stream: info.stream,
        ssn: info.ssn,
        flags,
        ppid: u32::from_be(info.ppid),
        context: info.context,
        timetolive: info.timetolive,
        tsn: info.tsn,
        cumtsn: info.cumtsn,
        assoc_id: info.assoc_id,
    }
}

/// Decode a `MSG_NOTIFICATION` payload into the delivery model.
///
/// A notification DREAM does not model (the authentication, sender-dry, and
/// stream-reset families, none of which its subscription enables) yields
/// `None`; the caller drops it rather than inventing a record, exactly as OTP's
/// driver does for the event types it does not parse.
fn decode_notification(bytes: &[u8]) -> Option<SctpEvent> {
    if bytes.len() < 4 {
        return None;
    }
    let sn_type = u16::from_ne_bytes([bytes[0], bytes[1]]);
    match sn_type {
        sys::SCTP_ASSOC_CHANGE => {
            let change = sys::decode::<sys::AssocChange>(bytes)?;
            Some(SctpEvent::AssocChange {
                state: assoc_state(change.state),
                error: change.error as u32,
                outbound_streams: change.outbound_streams as u32,
                inbound_streams: change.inbound_streams as u32,
                assoc_id: change.assoc_id,
            })
        }
        sys::SCTP_PEER_ADDR_CHANGE => {
            let change = sys::decode::<sys::PaddrChange>(bytes)?;
            Some(SctpEvent::PaddrChange {
                addr: sys::sockaddr_from_bytes(&change.addr),
                state: addr_state(change.state),
                error: change.error,
                assoc_id: change.assoc_id,
            })
        }
        sys::SCTP_SHUTDOWN_EVENT => {
            let event = sys::decode::<sys::ShutdownEvent>(bytes)?;
            Some(SctpEvent::ShutdownEvent {
                assoc_id: event.assoc_id,
            })
        }
        sys::SCTP_ADAPTATION_INDICATION => {
            let event = sys::decode::<sys::AdaptationEvent>(bytes)?;
            Some(SctpEvent::AdaptationEvent {
                // The driver reports this field host-ordered
                // (`sock_ntohl(sptr->sai_adaptation_ind)`).
                adaptation_ind: u32::from_be(event.adaptation_ind),
                assoc_id: event.assoc_id,
            })
        }
        sys::SCTP_PARTIAL_DELIVERY_EVENT => {
            let event = sys::decode::<sys::PdapiEvent>(bytes)?;
            Some(SctpEvent::PdapiEvent {
                assoc_id: event.assoc_id,
            })
        }
        sys::SCTP_SEND_FAILED => {
            let event = sys::decode::<sys::SendFailed>(bytes)?;
            let head = size_of::<sys::SendFailed>();
            let end = (event.sn_length as usize).min(bytes.len()).max(head);
            Some(SctpEvent::SendFailed {
                // `ssf_flags` is `SCTP_DATA_SENT` (1) or `SCTP_DATA_UNSENT` (0).
                data_sent: event.sn_flags == 1,
                error: event.error,
                info: sndrcvinfo_model(&event.info),
                assoc_id: event.assoc_id,
                data: bytes[head..end].to_vec(),
            })
        }
        sys::SCTP_REMOTE_ERROR => {
            let event = sys::decode::<sys::RemoteError>(bytes)?;
            let head = size_of::<sys::RemoteError>();
            let end = (event.sn_length as usize).min(bytes.len()).max(head);
            Some(SctpEvent::RemoteError {
                error: u16::from_be(event.error),
                assoc_id: event.assoc_id,
                causes: parse_error_causes(&bytes[head..end]),
            })
        }
        _ => None,
    }
}

/// Parse the error-cause codes out of an ERROR/ABORT chunk.
///
/// The chunk begins with a four-byte header whose last two bytes are the total
/// length, then a sequence of `(code, length)` causes. A truncated or
/// inconsistent chunk contributes the code `0`, which OTP uses as its explicit
/// truncation marker ("there is no error 0").
///
/// OTP: `sctp_parse_error_chunk` in `inet_drv.c`.
fn parse_error_causes(chunk: &[u8]) -> Vec<u16> {
    let mut causes = Vec::new();
    if chunk.len() < 8 {
        causes.push(0);
        return causes;
    }
    let declared = u16::from_be_bytes([chunk[2], chunk[3]]) as usize;
    let end = declared.min(chunk.len());
    let mut offset = 4usize;
    while offset < end {
        if end - offset < 4 {
            causes.push(0);
            return causes;
        }
        let code = u16::from_be_bytes([chunk[offset], chunk[offset + 1]]);
        let len = u16::from_be_bytes([chunk[offset + 2], chunk[offset + 3]]) as usize;
        causes.push(code);
        if len < 4 || end - offset < len {
            causes.push(0);
            return causes;
        }
        offset += len;
    }
    causes
}

// ---------------------------------------------------------------------------
// Receive
// ---------------------------------------------------------------------------

/// One decoded SCTP message, ready to become either a `recv` reply or an
/// active-mode delivery.
pub(crate) struct DecodedMessage {
    pub(crate) from: SocketAddr,
    pub(crate) ancillary: Vec<SctpSndRcvInfo>,
    pub(crate) payload: DecodedPayload,
}

pub(crate) enum DecodedPayload {
    Data(Vec<u8>),
    Event(SctpEvent),
}

/// The largest message DREAM will accept in one receive. Matches the UDP host's
/// landing area, which is itself the largest datagram an IPv4 socket delivers.
const RECV_BUFFER_BYTES: usize = 65536;

/// Await one message on an SCTP descriptor and decode it.
///
/// Returns `Ok(None)` for a notification DREAM does not model, so the caller
/// can loop rather than surfacing a message with no record behind it.
async fn recv_one(descriptor: &SctpDescriptor) -> std::io::Result<Option<DecodedMessage>> {
    if let Some(message) = descriptor.take_parked_receive() {
        return Ok(Some(message));
    }
    let mut buffer = vec![0u8; RECV_BUFFER_BYTES];
    loop {
        let mut guard = descriptor.io().readable().await?;
        let raw = sys::raw_fd(descriptor.socket());
        let result = guard.try_io(|_| sys::recv_message(raw, &mut buffer));
        let message = match result {
            Ok(Ok(message)) => message,
            Ok(Err(error)) => return Err(error),
            // Not actually ready: `try_io` cleared readiness, so loop.
            Err(_would_block) => continue,
        };
        // A zero-length read on a one-to-one SCTP socket is the peer's EOF.
        let Some(from) = message.from else {
            return Err(std::io::Error::from_raw_os_error(libc::ENOTCONN));
        };
        let ancillary = message
            .info
            .iter()
            .map(sndrcvinfo_model)
            .collect::<Vec<_>>();
        if message.notification {
            return Ok(
                decode_notification(&message.data).map(|event| DecodedMessage {
                    from,
                    ancillary,
                    payload: DecodedPayload::Event(event),
                }),
            );
        }
        return Ok(Some(DecodedMessage {
            from,
            ancillary,
            payload: DecodedPayload::Data(message.data),
        }));
    }
}

// ---------------------------------------------------------------------------
// gen_sctp:recv/1,2
// ---------------------------------------------------------------------------

enum SelectedSctpRecvIo {
    Message {
        message: DecodedMessage,
        list_mode: bool,
    },
    Error(erly_symbols::Atom),
}

struct SelectedSctpRecvResume(SelectedSctpRecvIo);

impl ResumeRecipe for SelectedSctpRecvResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let reply = match self.0 {
                SelectedSctpRecvIo::Message { message, list_mode } => {
                    SctpTrapReply::Recv { message, list_mode }
                }
                SelectedSctpRecvIo::Error(reason) => SctpTrapReply::Error(reason),
            };
            build_sctp_trap_reply(reply, builder)
        })
    }
}

fn selected_sctp_recv_resume(io: SelectedSctpRecvIo) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedSctpRecvResume(io))
}

fn selected_sctp_recv_timeout(term: TermRef<'_>) -> Result<Option<u64>, ExceptionSpec> {
    if let Some(atom) = selected_projection(term.as_atom())?
        && atom.as_str() == "infinity"
    {
        return Ok(None);
    }
    match term.as_small() {
        Some(milliseconds) if (0..i64::from(u32::MAX)).contains(&milliseconds) => {
            Ok(Some(milliseconds as u64))
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn selected_sctp_recv_admit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: dreamvm_term::ResourceRef,
    timeout_ms: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let (inner, list_mode, delivery_id) = match socket.with_value(|state| {
        (
            state.clone_inner(),
            !state.binary_mode(),
            state.delivery_id(),
        )
    }) {
        Ok(state) => state,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    if delivery_id
        .and_then(socket_delivery::active_mode)
        .is_some_and(|mode| mode.is_active())
    {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    }
    let Some(permit) = inner.passive_receive.acquire() else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("ealready"));
    };
    match crate::passive_receive::trap_receive(
        permit,
        async move {
            let Some(descriptor) = as_sctp(&inner.sock_handle) else {
                return SelectedSctpRecvIo::Error(erly_symbols::Atom::known("einval"));
            };
            let closed = inner.shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.is_closed() {
                return SelectedSctpRecvIo::Error(erly_symbols::Atom::known("closed"));
            }
            let receive = async {
                loop {
                    match recv_one(descriptor).await {
                        Ok(Some(message)) => {
                            return SelectedSctpRecvIo::Message { message, list_mode };
                        }
                        Ok(None) => continue,
                        Err(error) => return SelectedSctpRecvIo::Error(io_reason_atom(&error)),
                    }
                }
            };
            tokio::select! {
                biased;
                () = &mut closed => SelectedSctpRecvIo::Error(erly_symbols::Atom::known("closed")),
                result = async {
                    match timeout_ms {
                        None => receive.await,
                        Some(milliseconds) => match tokio::time::timeout(
                            Duration::from_millis(milliseconds),
                            receive,
                        ).await {
                            Ok(result) => result,
                            Err(_) => SelectedSctpRecvIo::Error(erly_symbols::Atom::known("timeout")),
                        },
                    }
                } => result,
            }
        },
        || SelectedSctpRecvIo::Error(erly_symbols::Atom::known("closed")),
        selected_sctp_recv_resume,
        || {
            selected_sctp_recv_resume(SelectedSctpRecvIo::Error(erly_symbols::Atom::known(
                "closed",
            )))
        },
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => {
            match call.return_built(args, &[], move |builder| {
                build_sctp_native_recv(io, builder)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    selected_open_raise(call, selected_sctp_error_install_failure(failure))
                }
            }
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_open_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_open_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "recv", arity = 1, cost = 25)]
pub fn bif_sctp_recv_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    selected_sctp_recv_admit(call, args, resource, None)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "recv", arity = 2, cost = 25)]
pub fn bif_sctp_recv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let timeout = match args.with_term_ref(1, selected_sctp_recv_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(ExceptionSpec::Badarg)) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
        }
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    selected_sctp_recv_admit(call, args, resource, timeout)
}

// ---------------------------------------------------------------------------
// Active-mode reader
// ---------------------------------------------------------------------------

/// A `connect` in flight, waiting for the association notification the reader
/// task would otherwise deliver.
pub(crate) struct PendingConnect {
    /// The exact waiter registration, used by cancellation to avoid clearing
    /// another caller's association notification.
    pub(crate) receipt: crate::resource::SctpPendingConnectReceipt,
    /// The peer `connect(2)` was issued against.
    pub(crate) peer: SocketAddr,
    /// Where to hand the matching `#sctp_assoc_change{}`.
    pub(crate) reply: tokio::sync::oneshot::Sender<SctpEvent>,
}

/// Cancellation owns only this waiter, even when a later connect has already
/// parked on the same descriptor. The receipt is rootless host state.
struct PendingConnectClaim {
    socket: Arc<DatagramSocket>,
    receipt: crate::resource::SctpPendingConnectReceipt,
}

impl Drop for PendingConnectClaim {
    fn drop(&mut self) {
        if let Some(descriptor) = as_sctp(&self.socket) {
            descriptor.clear_pending_connect(self.receipt);
        }
    }
}

/// Spawn the task that pumps SCTP messages into the delivery channel.
fn spawn_sctp_reader(
    inner: crate::udp::UdpInner,
    tx: std::sync::mpsc::Sender<socket_delivery::SocketMessage>,
    registry: Arc<SocketDeliveryRegistry>,
    delivery_id: u64,
    handle: &tokio::runtime::Handle,
) {
    handle.spawn(async move {
        use std::sync::atomic::Ordering;

        let Some(descriptor) = as_sctp(&inner.sock_handle) else {
            return;
        };
        let waker = registry.waker_for_registration(delivery_id);
        loop {
            // Arm the close signal before observing the closed flag: the
            // shutdown notification is a `notify_waiters` broadcast now that the
            // passive receive path waits on it too, so it stores no permit for a
            // reader that was between iterations when the close landed.
            let closed = inner.shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.is_closed() {
                break;
            }
            let changed = inner.arm_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if inner.active_budget.load(Ordering::SeqCst) == 0 {
                tokio::select! {
                    biased;
                    () = &mut closed => break,
                    _ = &mut changed => continue,
                }
            }
            let received = tokio::select! {
                biased;
                () = &mut closed => break,
                _ = &mut changed => continue,
                received = recv_one(descriptor) => received,
            };
            let message = match received {
                Ok(Some(message)) => message,
                // An unmodelled notification: skip it, exactly as the driver
                // does for the event types it does not parse.
                Ok(None) => continue,
                Err(_) => break,
            };
            // A concurrent setopts can turn the socket passive while the
            // descriptor read is in flight. Keep that one message ahead of
            // the kernel queue for the next passive recv or active re-arm.
            let budget = inner.active_budget.load(Ordering::SeqCst);
            if budget == 0 {
                descriptor.park_received(message);
                continue;
            }
            // A `connect` waiting on this association takes its notification
            // instead of the mailbox, reproducing `inet_sctp:connect_get_assoc`
            // consuming the message out of the caller's queue.
            if let DecodedPayload::Event(SctpEvent::AssocChange { .. }) = &message.payload
                && let Some(pending) = descriptor.take_pending_connect(message.from)
            {
                let DecodedPayload::Event(event) = &message.payload else {
                    unreachable!("association change has event payload")
                };
                let event = event.clone();
                if let Some(rearmed_once) = registry
                    .consume_sctp_connect_notification(delivery_id, || {
                        pending.reply.send(event).is_ok()
                    })
                {
                    if rearmed_once {
                        inner.arm_budget(ActiveMode::Once);
                    } else if budget > 0 {
                        inner.active_budget.store(budget - 1, Ordering::SeqCst);
                    }
                    continue;
                }
            }
            if budget > 0 {
                inner.active_budget.store(budget - 1, Ordering::SeqCst);
            }
            let list = inner.binary_mode.load(std::sync::atomic::Ordering::Relaxed) == 0;
            let payload = match message.payload {
                DecodedPayload::Data(data) => {
                    inner.stats.record_recv(data.len());
                    SctpPayload::Data { data, list }
                }
                DecodedPayload::Event(event) => SctpPayload::Event(event),
            };
            let delivery = socket_delivery::SocketMessage::Sctp {
                from: message.from,
                ancillary: message.ancillary,
                payload,
            };
            if tx.send(delivery).is_err() {
                break;
            }
            waker.wake();
        }
    });
}

// ---------------------------------------------------------------------------
// gen_sctp:connect/3,4,5 and connect_init/3,4,5
// ---------------------------------------------------------------------------

/// The peer leaves the lexical process borrow as either an IP socket address
/// or a host name to resolve on the asynchronous host lane.
enum SelectedSctpConnectTarget {
    Direct(SocketAddr, bool),
    Name(String, u16),
}

fn selected_sctp_host(term: TermRef<'_>) -> Result<SelectedSctpConnectTargetHost, ExceptionSpec> {
    if selected_projection(term.tuple_arity())?.is_some() {
        return selected_ip(term).map(SelectedSctpConnectTargetHost::Ip);
    }
    if let Some(name) = selected_projection(term.as_atom())? {
        let name = name.as_str();
        if !name.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(ExceptionSpec::Badarg);
        }
        let mut owned = String::new();
        owned
            .try_reserve_exact(name.len())
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        owned.push_str(name);
        return Ok(name
            .parse()
            .map(SelectedSctpConnectTargetHost::Ip)
            .unwrap_or(SelectedSctpConnectTargetHost::Name(owned)));
    }
    if !matches!(
        selected_projection(term.class())?,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return Err(ExceptionSpec::Badarg);
    }
    let bytes = selected_ip_bytes(term)?;
    if !bytes.iter().all(|byte| (0x21..=0x7e).contains(byte)) {
        return Err(ExceptionSpec::Badarg);
    }
    let name = String::from_utf8(bytes).map_err(|_| ExceptionSpec::Badarg)?;
    Ok(name
        .parse()
        .map(SelectedSctpConnectTargetHost::Ip)
        .unwrap_or(SelectedSctpConnectTargetHost::Name(name)))
}

enum SelectedSctpConnectTargetHost {
    Ip(IpAddr),
    Name(String),
}

fn selected_sctp_service(term: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    if let Some(number) = term.as_small() {
        return u16::try_from(number).map_err(|_| ExceptionSpec::Badarg);
    }
    let name = selected_atom(term)?;
    crate::net_nif::selected_named_service_port(name.as_str(), c"sctp").ok_or(ExceptionSpec::Badarg)
}

fn selected_sctp_addr_target(
    addr: TermRef<'_>,
    port: u16,
) -> Result<SelectedSctpConnectTarget, ExceptionSpec> {
    Ok(match selected_sctp_host(addr)? {
        SelectedSctpConnectTargetHost::Ip(ip) => {
            SelectedSctpConnectTarget::Direct(SocketAddr::new(ip, port), false)
        }
        SelectedSctpConnectTargetHost::Name(name) => SelectedSctpConnectTarget::Name(name, port),
    })
}

/// `inet:ensure_sockaddr/1` consumes the map as a whole. The bounded map
/// projection joins Flat and Hybrid entries under the owner borrow and exports
/// only scalar/short-tuple roles, not a resident word or map coordinate.
fn selected_sctp_sockaddr_target(
    map: TermRef<'_>,
) -> Result<SelectedSctpConnectTarget, ExceptionSpec> {
    let pairs = match selected_projection(map.bounded_map_pairs(32, 8))? {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
        RegionSetBoundedMapProjection::NotMap => return Err(ExceptionSpec::Badarg),
    };
    let mut family = None;
    let mut address = None;
    let mut loopback = false;
    let mut port = 0;
    let mut flowinfo = 0;
    let mut scope_id = 0;
    let mut saw_v6_extra = false;
    for (key, value) in pairs {
        let LexicalBoundedMapField::Atom(key) = key else {
            return Err(ExceptionSpec::Badarg);
        };
        match key.as_str() {
            "family" => match value {
                LexicalBoundedMapField::Atom(name) if name.as_str() == "inet" => {
                    family = Some(false)
                }
                LexicalBoundedMapField::Atom(name) if name.as_str() == "inet6" => {
                    family = Some(true)
                }
                _ => return Err(ExceptionSpec::Badarg),
            },
            "addr" => {
                let ip = match value {
                    LexicalBoundedMapField::Atom(name) if name.as_str() == "any" => {
                        address = None;
                        loopback = false;
                        continue;
                    }
                    LexicalBoundedMapField::Atom(name) if name.as_str() == "loopback" => {
                        address = None;
                        loopback = true;
                        continue;
                    }
                    LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 4 => {
                        let octets = parts
                            .iter()
                            .map(|part| u8::try_from(*part))
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| ExceptionSpec::Badarg)?;
                        IpAddr::V4(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]))
                    }
                    LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 8 => {
                        let segments = parts
                            .iter()
                            .map(|part| u16::try_from(*part))
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| ExceptionSpec::Badarg)?;
                        IpAddr::V6(Ipv6Addr::new(
                            segments[0],
                            segments[1],
                            segments[2],
                            segments[3],
                            segments[4],
                            segments[5],
                            segments[6],
                            segments[7],
                        ))
                    }
                    _ => return Err(ExceptionSpec::Badarg),
                };
                address = Some(ip);
                loopback = false;
            }
            "port" => {
                port = match value {
                    LexicalBoundedMapField::Small(value) => {
                        u16::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                    }
                    _ => return Err(ExceptionSpec::Badarg),
                };
            }
            "flowinfo" => {
                saw_v6_extra = true;
                flowinfo = match value {
                    LexicalBoundedMapField::Small(value) => {
                        u32::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                    }
                    _ => return Err(ExceptionSpec::Badarg),
                };
            }
            "scope_id" => {
                saw_v6_extra = true;
                scope_id = match value {
                    LexicalBoundedMapField::Small(value) => {
                        u32::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                    }
                    _ => return Err(ExceptionSpec::Badarg),
                };
            }
            _ => return Err(ExceptionSpec::Badarg),
        }
    }
    let v6 = family.ok_or(ExceptionSpec::Badarg)?;
    let address = address.unwrap_or({
        if v6 {
            IpAddr::V6(if loopback {
                Ipv6Addr::LOCALHOST
            } else {
                Ipv6Addr::UNSPECIFIED
            })
        } else {
            IpAddr::V4(if loopback {
                Ipv4Addr::LOCALHOST
            } else {
                Ipv4Addr::UNSPECIFIED
            })
        }
    });
    if address.is_ipv6() != v6 || (!v6 && saw_v6_extra) {
        return Err(ExceptionSpec::Badarg);
    }
    let address = match address {
        IpAddr::V4(address) => SocketAddr::new(IpAddr::V4(address), port),
        IpAddr::V6(address) => SocketAddr::V6(std::net::SocketAddrV6::new(
            address, port, flowinfo, scope_id,
        )),
    };
    Ok(SelectedSctpConnectTarget::Direct(address, true))
}

/// Preserve `prim_inet:chgopts/2`'s list order. A later failed option does not
/// undo earlier kernel writes on the already published descriptor.
enum SelectedSctpConnectOption {
    Sctp(crate::sctp_opts::SelectedOpenOption),
    Kernel(OpenOpts),
    Active(crate::tcp::ParsedActiveOpt),
    Binary(bool),
    Buffer(u32),
    SoftOnly,
}

fn selected_sctp_connect_option(
    option: TermRef<'_>,
) -> Result<SelectedSctpConnectOption, ExceptionSpec> {
    if let Some(name) = selected_projection(option.as_atom())? {
        return match name.as_str() {
            "binary" => Ok(SelectedSctpConnectOption::Binary(true)),
            "list" => Ok(SelectedSctpConnectOption::Binary(false)),
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    if selected_projection(option.tuple_arity())? != Some(2) {
        return Err(ExceptionSpec::Badarg);
    }
    let name = selected_field(option, 0, selected_atom)?;
    if name.as_str().starts_with("sctp_") {
        let sctp = selected_field(option, 1, |value| {
            crate::sctp_opts::selected_open_option(name.as_str(), value)
        })?;
        return Ok(SelectedSctpConnectOption::Sctp(sctp));
    }
    let mut parsed = OpenOpts::default();
    selected_open_option(option, &mut parsed)?;
    match name.as_str() {
        "active" => selected_field(option, 1, |value| {
            let update = match value.as_small() {
                Some(delta) => crate::tcp::ParsedActiveOpt::Delta(
                    i16::try_from(delta).map_err(|_| ExceptionSpec::Badarg)?,
                ),
                None => crate::tcp::ParsedActiveOpt::Mode(parsed.active),
            };
            Ok(SelectedSctpConnectOption::Active(update))
        }),
        "mode" => Ok(SelectedSctpConnectOption::Binary(parsed.binary_mode)),
        "buffer" => Ok(SelectedSctpConnectOption::Buffer(
            parsed.buffer.ok_or(ExceptionSpec::Badarg)?,
        )),
        "recbuf" | "sndbuf" | "priority" | "tos" | "ttl" | "dontroute" | "reuseaddr" | "linger"
        | "ipv6_v6only" => Ok(SelectedSctpConnectOption::Kernel(parsed)),
        name if ACCEPTED_SOFT_NAMES.contains(&name) => Ok(SelectedSctpConnectOption::SoftOnly),
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn selected_sctp_connect_options(
    opts: TermRef<'_>,
) -> Result<Vec<SelectedSctpConnectOption>, ExceptionSpec> {
    let mut output = Vec::new();
    let mut failure = None;
    let visit = selected_projection(opts.visit_list(65_536, |item| {
        let parsed = match item {
            TermRefListItem::Element(option) => selected_sctp_connect_option(option),
            TermRefListItem::ImproperTail(_) => Err(ExceptionSpec::Badarg),
        };
        match parsed {
            Ok(option) if output.try_reserve(1).is_ok() => output.push(option),
            Ok(_) => failure = Some(ExceptionSpec::SystemLimit),
            Err(error) => failure = Some(error),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        RegionSetListVisit::Proper { .. } => Ok(output),
        RegionSetListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

pub(crate) fn apply_selected_sctp_setopt_active(
    socket: &Resource<UdpSocketState>,
    resource: &dreamvm_term::ResourceRef,
    update: crate::tcp::ParsedActiveOpt,
    deliveries: &Arc<SocketDeliveryRegistry>,
    mut passive: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
) -> Result<(), erly_symbols::Atom> {
    let inner = socket
        .with_value(|state| state.clone_inner())
        .map_err(|_| erly_symbols::Atom::known("einval"))?;
    let serial = Arc::clone(&inner.active_transition);
    let _serial = serial
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (owner, delivery_id) = socket
        .with_value(|state| (state.owner(), state.delivery_id()))
        .map_err(|_| erly_symbols::Atom::known("einval"))?;
    let owner = owner.ok_or(erly_symbols::Atom::known("einval"))?;
    let current = delivery_id
        .and_then(|id| deliveries.active_mode(id))
        .unwrap_or(ActiveMode::Passive);
    let (mode, notify_passive) = crate::tcp::transition_active_mode(current, update)
        .map_err(|()| erly_symbols::Atom::known("einval"))?;
    if let Some(id) = delivery_id {
        if !deliveries.arm(id, mode, owner.clone(), None) {
            return Err(erly_symbols::Atom::known("closed"));
        }
        inner.arm_budget(mode);
    } else if mode.is_active() {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| erly_symbols::Atom::known("einval"))?;
        let identity = crate::classic_port::socket_identity(resource);
        let id = deliveries
            .register(owner.clone(), identity, SocketKind::Sctp)
            .ok_or(erly_symbols::Atom::known("einval"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        if !deliveries.arm(id, mode, owner.clone(), Some(rx)) {
            deliveries.deregister(id);
            return Err(erly_symbols::Atom::known("closed"));
        }
        inner.arm_budget(mode);
        socket
            .with_value(|state| state.set_delivery_id(id))
            .map_err(|_| {
                deliveries.deregister(id);
                erly_symbols::Atom::known("closed")
            })?;
        spawn_sctp_reader(inner.clone(), tx, Arc::clone(deliveries), id, &handle);
    }
    if notify_passive {
        if let Some(slot) = passive.as_mut() {
            if let Some(notice) = slot.take() {
                notice.commit();
            }
        } else {
            deliveries.notify_passive(
                owner,
                crate::classic_port::socket_identity(resource),
                SocketKind::Sctp,
            );
        }
    }
    Ok(())
}

fn apply_selected_sctp_connect_option(
    socket: &Resource<UdpSocketState>,
    resource: &dreamvm_term::ResourceRef,
    option: SelectedSctpConnectOption,
    registry: &Arc<SocketDeliveryRegistry>,
) -> Result<(), erly_symbols::Atom> {
    let inner = socket
        .with_value(|state| state.clone_inner())
        .map_err(|_| erly_symbols::Atom::known("closed"))?;
    if inner.is_closed() {
        return Err(erly_symbols::Atom::known("closed"));
    }
    let descriptor = as_sctp(&inner.sock_handle).ok_or(erly_symbols::Atom::known("einval"))?;
    match option {
        SelectedSctpConnectOption::Sctp(option) => {
            crate::sctp_opts::apply_selected_open_option(descriptor.socket(), &option)
                .map_err(|error| io_reason_atom(&error))?;
        }
        SelectedSctpConnectOption::Kernel(option) => {
            apply_open_kernel_opts(descriptor.socket(), &option)
                .map_err(|error| io_reason_atom(&error))?;
            if let Some(priority) = option.priority {
                socket
                    .with_value(|state| {
                        state.update_soft_opts(|soft| {
                            soft.priority = priority;
                            soft.priority_explicit = true;
                        });
                    })
                    .map_err(|_| erly_symbols::Atom::known("closed"))?;
            }
        }
        SelectedSctpConnectOption::Active(update) => {
            apply_selected_sctp_setopt_active(socket, resource, update, registry, None)?;
        }
        SelectedSctpConnectOption::Binary(binary) => {
            socket
                .with_value(|state| state.set_binary_mode(binary))
                .map_err(|_| erly_symbols::Atom::known("closed"))?;
        }
        SelectedSctpConnectOption::Buffer(size) => {
            socket
                .with_value(|state| state.update_soft_opts(|soft| soft.buffer = size))
                .map_err(|_| erly_symbols::Atom::known("closed"))?;
        }
        SelectedSctpConnectOption::SoftOnly => {}
    }
    Ok(())
}

fn selected_sctp_connect_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: SctpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if matches!(reply, SctpTrapReply::Badarg) {
        return selected_open_raise(call, ExceptionSpec::Badarg);
    }
    call.return_built(args, &[], move |builder| {
        build_sctp_native_connect(reply, builder)
    })
    .unwrap_or_else(|failure| {
        selected_open_raise(call, selected_sctp_error_install_failure(failure))
    })
}

async fn selected_sctp_resolve_connect_target(
    target: SelectedSctpConnectTarget,
    descriptor: &SctpDescriptor,
    timeout_ms: Option<u64>,
) -> Result<SocketAddr, erly_symbols::Atom> {
    let ipv6 = descriptor
        .socket()
        .local_addr()
        .ok()
        .is_some_and(|address| address.as_socket_ipv6().is_some());
    match target {
        SelectedSctpConnectTarget::Direct(target, from_map) => {
            if !from_map && target.is_ipv6() != ipv6 {
                Err(erly_symbols::Atom::known("eafnosupport"))
            } else {
                Ok(target)
            }
        }
        SelectedSctpConnectTarget::Name(name, port) => {
            let lookup = async {
                let addresses = tokio::net::lookup_host((name.as_str(), port))
                    .await
                    .map_err(|_| erly_symbols::Atom::known("nxdomain"))?;
                addresses
                    .into_iter()
                    .find(|address| address.is_ipv6() == ipv6)
                    .ok_or(erly_symbols::Atom::known("nxdomain"))
            };
            match timeout_ms {
                None => lookup.await,
                Some(milliseconds) => {
                    tokio::time::timeout(Duration::from_millis(milliseconds), lookup)
                        .await
                        .unwrap_or(Err(erly_symbols::Atom::known("timeout")))
                }
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the host future retains distinct socket ownership, delivery authority, runtime, normalized request, and wait policy across suspension"
)]
async fn selected_sctp_connect_host(
    socket: Resource<UdpSocketState>,
    resource: dreamvm_term::ResourceRef,
    inner: crate::udp::UdpInner,
    registry: Arc<SocketDeliveryRegistry>,
    _handle: tokio::runtime::Handle,
    target: SelectedSctpConnectTarget,
    options: Result<Vec<SelectedSctpConnectOption>, erly_symbols::Atom>,
    timeout_ms: Option<u64>,
    wait_for_assoc: bool,
) -> SctpTrapReply {
    let started = tokio::time::Instant::now();
    let Some(descriptor) = as_sctp(&inner.sock_handle) else {
        return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
    };
    let target = match selected_sctp_resolve_connect_target(target, descriptor, timeout_ms).await {
        Ok(target) => target,
        Err(reason) => return SctpTrapReply::Error(reason),
    };
    if inner.is_closed() {
        return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
    }
    let options = match options {
        Ok(options) => options,
        Err(reason) => return SctpTrapReply::Error(reason),
    };
    for option in options {
        if let Err(reason) =
            apply_selected_sctp_connect_option(&socket, &resource, option, &registry)
        {
            return SctpTrapReply::Error(reason);
        }
    }
    let (list_mode, delivery_id) =
        match socket.with_value(|state| (!state.binary_mode(), state.delivery_id())) {
            Ok(state) => state,
            Err(_) => return SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        };
    let active = delivery_id
        .and_then(|id| registry.active_mode(id))
        .unwrap_or(ActiveMode::Passive);
    let waiter = if wait_for_assoc && active.is_active() {
        match descriptor.park_pending_connect(target) {
            Ok((receipt, receiver)) => Some((
                PendingConnectClaim {
                    socket: Arc::clone(&inner.sock_handle),
                    receipt,
                },
                receiver,
            )),
            Err(()) => return SctpTrapReply::Error(erly_symbols::Atom::known("enomem")),
        }
    } else {
        None
    };
    if inner.is_closed() {
        return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
    }
    match socket2::SockRef::from(descriptor.socket()).connect(&target.into()) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => {}
        Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
    }
    if !wait_for_assoc {
        return SctpTrapReply::Atom(erly_symbols::Atom::known("ok"));
    }
    let wait = async {
        match waiter {
            Some((_claim, receiver)) => match receiver.await {
                Ok(event) => SctpTrapReply::Assoc(event),
                Err(_) => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
            },
            None => loop {
                match recv_one(descriptor).await {
                    Ok(Some(message)) => {
                        if message.from == target
                            && matches!(
                                &message.payload,
                                DecodedPayload::Event(SctpEvent::AssocChange { .. })
                            )
                        {
                            let DecodedPayload::Event(event) = message.payload else {
                                unreachable!("matching association event has event payload")
                            };
                            return SctpTrapReply::Assoc(event);
                        }
                        return SctpTrapReply::Unexpected { message, list_mode };
                    }
                    Ok(None) => continue,
                    Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
                }
            },
        }
    };
    match timeout_ms {
        None => wait.await,
        Some(milliseconds) => {
            let elapsed = started.elapsed().as_millis();
            let remaining = milliseconds.saturating_sub(u64::try_from(elapsed).unwrap_or(u64::MAX));
            tokio::time::timeout(Duration::from_millis(remaining), wait)
                .await
                .unwrap_or(SctpTrapReply::Error(erly_symbols::Atom::known("timeout")))
        }
    }
}

fn selected_sctp_connect_admit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: dreamvm_term::ResourceRef,
    target: SelectedSctpConnectTarget,
    options: Result<Vec<SelectedSctpConnectOption>, erly_symbols::Atom>,
    timeout_ms: Option<u64>,
    wait_for_assoc: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let inner = match socket.with_value(|state| state.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_open_raise(call, ExceptionSpec::NoRuntime),
    };
    let registry = socket_delivery::current_or_fallback();
    let (cancel_sender, cancel_receiver) = tokio::sync::oneshot::channel::<()>();
    let future = async move {
        let shutdown = Arc::clone(&inner.shutdown);
        let closed = shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if inner.is_closed() {
            return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
        }
        tokio::select! {
            biased;
            _ = cancel_receiver => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
            () = &mut closed => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
            result = selected_sctp_connect_host(
                socket, resource, inner, registry, handle, target, options,
                timeout_ms, wait_for_assoc,
            ) => result,
        }
    };
    match trap_io_build(
        future,
        || SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        selected_sctp_send_resume,
        || selected_sctp_send_resume(SctpTrapReply::Error(erly_symbols::Atom::known("closed"))),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => {
            selected_sctp_connect_terminal(call, args, reply)
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let _cancel_on_drop = cancel_sender;
                future.await
            }))
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_open_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_open_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

fn selected_sctp_connect_arg<T>(
    args: BifArgs<'_>,
    ordinal: usize,
    read: impl for<'term> FnOnce(TermRef<'term>) -> Result<T, ExceptionSpec>,
) -> Result<T, ExceptionSpec> {
    match args.with_term_ref(ordinal, read) {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn selected_sctp_connect_entry<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_map: bool,
    opts_ordinal: usize,
    timeout_ordinal: Option<usize>,
    wait_for_assoc: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let options_class = match selected_sctp_connect_arg(args, opts_ordinal, |opts| {
        selected_projection(opts.class())
    }) {
        Ok(class) => class,
        Err(exception) => return selected_open_raise(call, exception),
    };
    if !matches!(
        options_class,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return selected_open_raise(call, ExceptionSpec::Badarg);
    }
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    if lookup_sctp(&resource).is_none() {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    }
    let port = if has_map {
        None
    } else {
        Some(
            match selected_sctp_connect_arg(args, 2, selected_sctp_service) {
                Ok(port) => port,
                Err(ExceptionSpec::Badarg) => {
                    return selected_sctp_listen_error(
                        call,
                        args,
                        erly_symbols::Atom::known("einval"),
                    );
                }
                Err(exception) => return selected_open_raise(call, exception),
            },
        )
    };
    let timeout_ms = match timeout_ordinal {
        Some(ordinal) => match selected_sctp_connect_arg(args, ordinal, selected_sctp_recv_timeout)
        {
            Ok(timeout) => timeout,
            Err(exception) => return selected_open_raise(call, exception),
        },
        None => None,
    };
    let target = if has_map {
        selected_sctp_connect_arg(args, 1, selected_sctp_sockaddr_target)
    } else {
        let port = port.expect("address form parsed one service port");
        selected_sctp_connect_arg(args, 1, |address| selected_sctp_addr_target(address, port))
    };
    let target = match target {
        Ok(target) => target,
        Err(ExceptionSpec::Badarg) if !has_map => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
        }
        Err(exception) => return selected_open_raise(call, exception),
    };
    let options = match selected_sctp_connect_arg(args, opts_ordinal, selected_sctp_connect_options)
    {
        Ok(options) => Ok(options),
        Err(ExceptionSpec::Badarg) => Err(erly_symbols::Atom::known("einval")),
        Err(exception) => return selected_open_raise(call, exception),
    };
    selected_sctp_connect_admit(
        call,
        args,
        resource,
        target,
        options,
        timeout_ms,
        wait_for_assoc,
    )
}

fn selected_sctp_connect_four<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    wait_for_assoc: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let second =
        match selected_sctp_connect_arg(args, 1, |second| selected_projection(second.class())) {
            Ok(class) => class,
            Err(exception) => return selected_open_raise(call, exception),
        };
    if matches!(second, LexicalTermClass::Map { .. }) {
        selected_sctp_connect_entry(call, args, true, 2, Some(3), wait_for_assoc)
    } else {
        selected_sctp_connect_entry(call, args, false, 3, None, wait_for_assoc)
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 3, cost = 40)]
pub fn bif_sctp_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, true, 2, None, true)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 4, cost = 40)]
pub fn bif_sctp_connect_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_four(call, args, true)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 5, cost = 40)]
pub fn bif_sctp_connect_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, false, 3, Some(4), true)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 3, cost = 30)]
pub fn bif_sctp_connect_init_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, true, 2, None, false)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 4, cost = 30)]
pub fn bif_sctp_connect_init_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_four(call, args, false)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 5, cost = 30)]
pub fn bif_sctp_connect_init_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, false, 3, Some(4), false)
}

fn selected_sockaddr_item(term: TermRef<'_>) -> Result<(IpAddr, u16), ExceptionSpec> {
    if let Ok(LexicalTermClass::Map { .. }) = selected_projection(term.class()) {
        let target = selected_sctp_sockaddr_target(term)?;
        return match target {
            SelectedSctpConnectTarget::Direct(addr, _) => Ok((addr.ip(), addr.port())),
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    if let Some(2) = selected_projection(term.tuple_arity())? {
        if let Ok(fam) = selected_field(term, 0, selected_atom)
            && (fam.as_str() == "inet" || fam.as_str() == "inet6")
        {
            return selected_field(term, 1, selected_sockaddr_item);
        }
        let ip = selected_field(term, 0, selected_ip)?;
        let port = selected_field(term, 1, |second| {
            u16::try_from(selected_small(second)?).map_err(|_| ExceptionSpec::Badarg)
        })?;
        return Ok((ip, port));
    }
    Err(ExceptionSpec::Badarg)
}

fn selected_sockaddrs_3(term: TermRef<'_>) -> Result<Vec<(IpAddr, u16)>, ExceptionSpec> {
    let mut raw_addrs = Vec::new();
    let mut failure = None;
    let visit = selected_projection(term.visit_list(65_536, |item| {
        let parsed = match item {
            TermRefListItem::Element(elem) => selected_sockaddr_item(elem),
            TermRefListItem::ImproperTail(_) => Err(ExceptionSpec::Badarg),
        };
        match parsed {
            Ok(addr) if raw_addrs.try_reserve(1).is_ok() => raw_addrs.push(addr),
            Ok(_) => failure = Some(ExceptionSpec::SystemLimit),
            Err(error) => failure = Some(error),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(visit, RegionSetListVisit::Proper { .. }) || raw_addrs.is_empty() {
        return Err(ExceptionSpec::Badarg);
    }
    let mut common_port = None;
    for &(_ip, port) in &raw_addrs {
        if port > 0 {
            if let Some(cp) = common_port {
                if cp != port {
                    return Err(ExceptionSpec::Badarg);
                }
            } else {
                common_port = Some(port);
            }
        }
    }
    let port = common_port.ok_or(ExceptionSpec::Badarg)?;
    let result = raw_addrs.into_iter().map(|(ip, _)| (ip, port)).collect();
    Ok(result)
}

fn selected_sctp_connectx_entry_3<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let options_class =
        match selected_sctp_connect_arg(args, 2, |opts| selected_projection(opts.class())) {
            Ok(class) => class,
            Err(exception) => return selected_open_raise(call, exception),
        };
    if !matches!(
        options_class,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return selected_open_raise(call, ExceptionSpec::Badarg);
    }
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let addrs = match selected_sctp_connect_arg(args, 1, selected_sockaddrs_3) {
        Ok(addrs) => addrs,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let options = match selected_sctp_connect_arg(args, 2, selected_sctp_connect_options) {
        Ok(options) => options,
        Err(ExceptionSpec::Badarg) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
        }
        Err(exception) => return selected_open_raise(call, exception),
    };
    let registry = socket_delivery::current_or_fallback();
    for option in options {
        if let Err(reason) =
            apply_selected_sctp_connect_option(&socket, &resource, option, &registry)
        {
            return selected_sctp_connect_terminal(call, args, SctpTrapReply::Error(reason));
        }
    }
    let (inner, _) = match socket.with_value(|state| (state.clone_inner(), ())) {
        Ok(inner) => inner,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    if inner.is_closed() {
        return selected_sctp_connect_terminal(
            call,
            args,
            SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        );
    }
    let Some(descriptor) = as_sctp(&inner.sock_handle) else {
        return selected_sctp_connect_terminal(
            call,
            args,
            SctpTrapReply::Error(erly_symbols::Atom::known("einval")),
        );
    };
    let is_ipv6 = descriptor
        .socket()
        .local_addr()
        .ok()
        .is_some_and(|address| address.as_socket_ipv6().is_some());
    use std::os::fd::AsRawFd;
    let res = sys::sctp_connectx(descriptor.socket().as_raw_fd(), is_ipv6, &addrs);
    let reply = match res {
        Ok(assoc_id) => SctpTrapReply::AssocId(assoc_id),
        Err(errno) => {
            SctpTrapReply::Error(io_reason_atom(&std::io::Error::from_raw_os_error(errno)))
        }
    };
    selected_sctp_connect_terminal(call, args, reply)
}

fn selected_sctp_connectx_entry_4_5<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    timeout_ordinal: Option<usize>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let addrs_class =
        match selected_sctp_connect_arg(args, 1, |addrs| selected_projection(addrs.class())) {
            Ok(class) => class,
            Err(exception) => return selected_open_raise(call, exception),
        };
    if !matches!(
        addrs_class,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return selected_open_raise(call, ExceptionSpec::Badarg);
    }
    if matches!(addrs_class, LexicalTermClass::Nil) {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    }
    let port = match selected_sctp_connect_arg(args, 2, selected_sctp_service) {
        Ok(port) => port,
        Err(ExceptionSpec::Badarg) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
        }
        Err(exception) => return selected_open_raise(call, exception),
    };
    let options_class =
        match selected_sctp_connect_arg(args, 3, |opts| selected_projection(opts.class())) {
            Ok(class) => class,
            Err(exception) => return selected_open_raise(call, exception),
        };
    if !matches!(
        options_class,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return selected_open_raise(call, ExceptionSpec::Badarg);
    }
    let options = match selected_sctp_connect_arg(args, 3, selected_sctp_connect_options) {
        Ok(options) => options,
        Err(ExceptionSpec::Badarg) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
        }
        Err(exception) => return selected_open_raise(call, exception),
    };
    let timeout_ms = match timeout_ordinal {
        Some(ordinal) => match selected_sctp_connect_arg(args, ordinal, selected_sctp_recv_timeout)
        {
            Ok(timeout) => timeout,
            Err(exception) => return selected_open_raise(call, exception),
        },
        None => None,
    };
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let hosts = match selected_sctp_connect_arg(args, 1, |addrs| {
        let mut list = Vec::new();
        let mut failure = None;
        let visit = selected_projection(addrs.visit_list(65_536, |item| {
            let parsed = match item {
                TermRefListItem::Element(elem) => selected_sctp_host(elem),
                TermRefListItem::ImproperTail(_) => Err(ExceptionSpec::Badarg),
            };
            match parsed {
                Ok(host) if list.try_reserve(1).is_ok() => list.push(host),
                Ok(_) => failure = Some(ExceptionSpec::SystemLimit),
                Err(error) => failure = Some(error),
            }
            failure.is_none()
        }))?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        if !matches!(visit, RegionSetListVisit::Proper { .. }) || list.is_empty() {
            return Err(ExceptionSpec::Badarg);
        }
        Ok(list)
    }) {
        Ok(hosts) => hosts,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let (inner, _) = match socket.with_value(|state| (state.clone_inner(), ())) {
        Ok(inner) => inner,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    if inner.is_closed() {
        return selected_sctp_connect_terminal(
            call,
            args,
            SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        );
    }
    let Some(descriptor) = as_sctp(&inner.sock_handle) else {
        return selected_sctp_connect_terminal(
            call,
            args,
            SctpTrapReply::Error(erly_symbols::Atom::known("einval")),
        );
    };
    let is_ipv6 = descriptor
        .socket()
        .local_addr()
        .ok()
        .is_some_and(|address| address.as_socket_ipv6().is_some());

    let registry = socket_delivery::current_or_fallback();

    let has_names = hosts
        .iter()
        .any(|h| matches!(h, SelectedSctpConnectTargetHost::Name(_)));
    if !has_names {
        for option in options {
            if let Err(reason) =
                apply_selected_sctp_connect_option(&socket, &resource, option, &registry)
            {
                return selected_sctp_connect_terminal(call, args, SctpTrapReply::Error(reason));
            }
        }
        let mut addrs = Vec::with_capacity(hosts.len());
        for host in hosts {
            match host {
                SelectedSctpConnectTargetHost::Ip(ip) => addrs.push((ip, port)),
                SelectedSctpConnectTargetHost::Name(_) => unreachable!(),
            }
        }
        use std::os::fd::AsRawFd;
        let res = sys::sctp_connectx(descriptor.socket().as_raw_fd(), is_ipv6, &addrs);
        let reply = match res {
            Ok(assoc_id) => SctpTrapReply::AssocId(assoc_id),
            Err(errno) => {
                SctpTrapReply::Error(io_reason_atom(&std::io::Error::from_raw_os_error(errno)))
            }
        };
        return selected_sctp_connect_terminal(call, args, reply);
    }

    let (cancel_sender, cancel_receiver) = tokio::sync::oneshot::channel::<()>();
    let future = async move {
        let shutdown = Arc::clone(&inner.shutdown);
        let closed = shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if inner.is_closed() {
            return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
        }
        tokio::select! {
            biased;
            _ = cancel_receiver => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
            () = &mut closed => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
            result = async {
                let mut addrs = Vec::with_capacity(hosts.len());
                for host in hosts {
                    match host {
                        SelectedSctpConnectTargetHost::Ip(ip) => addrs.push((ip, port)),
                        SelectedSctpConnectTargetHost::Name(name) => {
                            let lookup = async {
                                let iter = tokio::net::lookup_host((name.as_str(), port))
                                    .await
                                    .map_err(|_| ())?;
                                iter.into_iter()
                                    .find(|a| a.is_ipv6() == is_ipv6)
                                    .map(|a| a.ip())
                                    .ok_or(())
                            };
                            let resolved = match timeout_ms {
                                None => lookup.await,
                                Some(milliseconds) => {
                                    tokio::time::timeout(Duration::from_millis(milliseconds), lookup)
                                        .await
                                        .unwrap_or(Err(()))
                                }
                            };
                            match resolved {
                                Ok(ip) => addrs.push((ip, port)),
                                Err(()) => return SctpTrapReply::Badarg,
                            }
                        }
                    }
                }
                for option in options {
                    if let Err(reason) = apply_selected_sctp_connect_option(
                        &socket, &resource, option, &registry,
                    ) {
                        return SctpTrapReply::Error(reason);
                    }
                }
                let Some(descriptor) = as_sctp(&inner.sock_handle) else {
                    return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
                };
                use std::os::fd::AsRawFd;
                let res = sys::sctp_connectx(descriptor.socket().as_raw_fd(), is_ipv6, &addrs);
                match res {
                    Ok(assoc_id) => SctpTrapReply::AssocId(assoc_id),
                    Err(errno) => {
                        SctpTrapReply::Error(io_reason_atom(&std::io::Error::from_raw_os_error(errno)))
                    }
                }
            } => result,
        }
    };
    match trap_io_build(
        future,
        || SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        selected_sctp_send_resume,
        || selected_sctp_send_resume(SctpTrapReply::Error(erly_symbols::Atom::known("closed"))),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => {
            selected_sctp_connect_terminal(call, args, reply)
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let _cancel_on_drop = cancel_sender;
                future.await
            }))
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_open_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_open_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 3, cost = 30)]
pub fn bif_sctp_connectx_init_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connectx_entry_3(call, args)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 4, cost = 30)]
pub fn bif_sctp_connectx_init_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connectx_entry_4_5(call, args, None)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 5, cost = 30)]
pub fn bif_sctp_connectx_init_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connectx_entry_4_5(call, args, Some(4))
}

// ---------------------------------------------------------------------------
// gen_sctp:send/3,4, eof/2, abort/2
// ---------------------------------------------------------------------------

struct SelectedSctpSendResume(SctpTrapReply);

impl ResumeRecipe for SelectedSctpSendResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        if matches!(self.0, SctpTrapReply::Badarg) {
            return context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
                builder.select_result(reason)
            });
        }
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build_sctp_trap_reply(self.0, builder)
        })
    }
}

fn selected_sctp_send_resume(reply: SctpTrapReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedSctpSendResume(reply))
}

/// prim_inet:type_value_record throws this exact source-backed type reason.
/// The original record is a builder argument root, so GC may rewrite it while
/// the error term is built without copying or exposing a resident word.
fn selected_sctp_type_error_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    field: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[1], move |builder| {
        let zero = builder.small(0)?;
        let empty = builder.nil()?;
        let uint16 = native_sctp_atom(builder, "uint16")?;
        let uint32 = native_sctp_atom(builder, "uint32")?;
        let uint16_default = crate::selected_build::list(builder, &[uint16, zero])?;
        let uint32_default = crate::selected_build::list(builder, &[uint32, zero])?;
        let mut enum_pairs = Vec::new();
        enum_pairs
            .try_reserve_exact(4)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (name, value) in [
            ("unordered", i64::from(sys::SCTP_UNORDERED)),
            ("addr_over", i64::from(sys::SCTP_ADDR_OVER)),
            ("abort", i64::from(sys::SCTP_ABORT)),
            // prim_inet's option grammar uses its own compact flag bit.
            // The native send path translates this to Linux SCTP_EOF.
            ("eof", 8),
        ] {
            let name = native_sctp_atom(builder, name)?;
            let value = builder.small(value)?;
            enum_pairs.push(builder.tuple(&[name, value])?);
        }
        let enum_pairs = crate::selected_build::list(builder, &enum_pairs)?;
        let bitenum = native_sctp_atom(builder, "bitenumlist")?;
        let bitenum_type = builder.tuple(&[bitenum, enum_pairs, uint16])?;
        let flags_type = crate::selected_build::list(builder, &[bitenum_type, empty])?;
        let assoc = native_sctp_atom(builder, "sctp_assoc_id")?;
        let assoc_default = crate::selected_build::list(builder, &[assoc, zero])?;
        let assoc_type = crate::selected_build::list(builder, &[assoc_default])?;
        let tag = native_sctp_atom(builder, "sctp_sndrcvinfo")?;
        let types = builder.tuple(&[
            tag,
            uint16_default,
            empty,
            flags_type,
            uint32_default,
            uint32_default,
            uint32_default,
            empty,
            empty,
            assoc_type,
        ])?;
        let record = native_sctp_atom(builder, "record")?;
        let set = native_sctp_atom(builder, "set")?;
        let values = builder.argument(0)?;
        let field = builder.small(field as i64)?;
        let detail = builder.tuple(&[record, set, types, values, field])?;
        let type_atom = native_sctp_atom(builder, "type")?;
        let reason = builder.tuple(&[type_atom, detail])?;
        let error = native_sctp_atom(builder, "error")?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_open_raise(call, selected_sctp_error_install_failure(failure))
    })
}

fn selected_sctp_send_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: SctpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        SctpTrapReply::Atom(atom) => call.return_atom(args, atom).unwrap_or_else(|failure| {
            selected_open_raise(call, selected_sctp_error_install_failure(failure))
        }),
        SctpTrapReply::Error(reason) => selected_sctp_listen_error(call, args, reason),
        _ => selected_open_raise(call, ExceptionSpec::RustPanic),
    }
}

fn selected_sctp_send_admit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: dreamvm_term::ResourceRef,
    info: sys::SndRcvInfo,
    data: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let inner = match socket.with_value(|state| state.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    let (cancel_sender, cancel_receiver) = tokio::sync::oneshot::channel::<()>();
    match trap_io_build(
        async move {
            let Some(descriptor) = as_sctp(&inner.sock_handle) else {
                return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
            };
            let closed = inner.shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.is_closed() {
                return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
            }
            let mut cancel_receiver = cancel_receiver;
            loop {
                let mut guard = tokio::select! {
                    biased;
                    _ = &mut cancel_receiver => {
                        return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
                    }
                    () = &mut closed => {
                        return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
                    }
                    ready = descriptor.io().writable() => match ready {
                        Ok(guard) => guard,
                        Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
                    },
                };
                if inner.is_closed() {
                    return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
                }
                let raw = sys::raw_fd(descriptor.socket());
                match guard.try_io(|_| sys::send_message(raw, &data, None, Some(&info))) {
                    Ok(Ok(sent)) => {
                        inner.stats.record_send(sent);
                        return SctpTrapReply::Atom(erly_symbols::Atom::known("ok"));
                    }
                    Ok(Err(error)) => return SctpTrapReply::Error(io_reason_atom(&error)),
                    Err(_would_block) => continue,
                }
            }
        },
        || SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
        selected_sctp_send_resume,
        || selected_sctp_send_resume(SctpTrapReply::Error(erly_symbols::Atom::known("closed"))),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_sctp_send_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let _cancel_on_drop = cancel_sender;
                future.await
            }))
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_open_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_open_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "send", arity = 3, cost = 20)]
pub fn bif_sctp_send_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let info = match args.with_term_ref(1, selected_sctp_send_info) {
        Ok(Ok(info)) => info,
        Ok(Err(SelectedSctpInfoFailure::Exception(exception))) => {
            return selected_open_raise(call, exception);
        }
        Ok(Err(SelectedSctpInfoFailure::RecordField(field))) => {
            return selected_sctp_type_error_terminal(call, args, field);
        }
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(2, selected_sctp_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    selected_sctp_send_admit(call, args, resource, info, data)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "send", arity = 4, cost = 20)]
pub fn bif_sctp_send_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let assoc_id = match args.with_term_ref(1, |assoc| selected_sctp_assoc_id(assoc, true)) {
        Ok(Ok(assoc_id)) => assoc_id,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let stream = match args.with_term_ref(2, |term| {
        u16::try_from(selected_small(term)?).map_err(|_| ExceptionSpec::Badarg)
    }) {
        Ok(Ok(stream)) => stream,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(3, selected_sctp_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let handle = match socket.with_value(|state| state.inner().sock_handle.clone()) {
        Ok(handle) => handle,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    let Some(descriptor) = as_sctp(&handle) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    };
    let defaults = sys::get_opt(
        descriptor.socket(),
        sys::SCTP_DEFAULT_SEND_PARAM,
        &sys::SndRcvInfo {
            assoc_id,
            ..Default::default()
        },
    )
    .unwrap_or_default();
    let info = sys::SndRcvInfo {
        stream,
        ssn: 0,
        flags: defaults.flags,
        pad: 0,
        ppid: defaults.ppid,
        context: defaults.context,
        timetolive: defaults.timetolive,
        tsn: 0,
        cumtsn: 0,
        assoc_id,
    };
    selected_sctp_send_admit(call, args, resource, info, data)
}

fn selected_sctp_eof_or_abort<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    flag: u16,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let assoc_id = match args.with_term_ref(1, |assoc| selected_sctp_assoc_id(assoc, false)) {
        Ok(Ok(assoc_id)) => assoc_id,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let info = sys::SndRcvInfo {
        flags: flag,
        assoc_id,
        ..Default::default()
    };
    selected_sctp_send_admit(call, args, resource, info, Vec::new())
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "eof", arity = 2, cost = 15)]
pub fn bif_sctp_eof_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_eof_or_abort(call, args, sys::SCTP_EOF)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "abort", arity = 2, cost = 15)]
pub fn bif_sctp_abort_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_eof_or_abort(call, args, sys::SCTP_ABORT)
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "peeloff", arity = 2, cost = 30)]
pub fn bif_sctp_peeloff_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_open_raise(call, ExceptionSpec::NoRuntime),
    };
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let assoc_id = match args.with_term_ref(1, |assoc| selected_sctp_assoc_id(assoc, false)) {
        Ok(Ok(assoc_id)) => assoc_id,
        Ok(Err(exception)) => return selected_open_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_open_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_open_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(res) = lookup_sctp(&resource) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    };
    let (inner, binary_mode, soft_opts, parent_delivery) = match res.with_value(|state| {
        (
            state.clone_inner(),
            state.binary_mode(),
            state.soft_opts(),
            state.delivery_id(),
        )
    }) {
        Ok(state) => state,
        Err(_) => {
            return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
        }
    };
    if inner.is_closed() {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("closed"));
    }
    let Some(descriptor) = as_sctp(&inner.sock_handle) else {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    };
    let mut buf = [0u8; 8];
    buf[0..4].copy_from_slice(&assoc_id.to_ne_bytes());
    buf[4..8].copy_from_slice(&(-1_i32).to_ne_bytes());
    let read = match crate::raw_sockopt::raw_getsockopt_into(
        descriptor.socket(),
        sys::IPPROTO_SCTP,
        102,
        &mut buf,
    ) {
        Ok(read) => read,
        Err(error) => return selected_sctp_listen_error(call, args, io_reason_atom(&error)),
    };
    if read < 8 {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    }
    let new_fd = i32::from_ne_bytes(buf[4..8].try_into().expect("4-byte descriptor"));
    if new_fd < 0 {
        return selected_sctp_listen_error(call, args, erly_symbols::Atom::known("einval"));
    }
    let peeled = crate::raw_sockopt::adopt_raw_socket(new_fd);
    if let Err(error) = peeled.set_nonblocking(true) {
        return selected_sctp_listen_error(call, args, io_reason_atom(&error));
    }
    if let Ok(nodelay) = sys::get_opt::<i32>(descriptor.socket(), sys::SCTP_NODELAY, &0) {
        let _ = sys::set_opt(&peeled, sys::SCTP_NODELAY, &nodelay);
    }
    if soft_opts.priority_explicit {
        let _ = crate::resource::socket_set_priority(&peeled, soft_opts.priority);
    }
    if let Ok(linger) = descriptor.socket().linger() {
        let _ = peeled.set_linger(linger);
    }
    if let Ok(reuse) = descriptor.socket().reuse_address() {
        let _ = peeled.set_reuse_address(reuse);
    }
    if let Ok(ttl) = descriptor.socket().ttl() {
        let _ = peeled.set_ttl(ttl);
    }
    let new_descriptor = match tokio::io::unix::AsyncFd::new(peeled) {
        Ok(io) => SctpDescriptor::new(io),
        Err(error) => return selected_sctp_listen_error(call, args, io_reason_atom(&error)),
    };
    let owner = async_bif::owning_pid_attribution();
    let state = UdpSocketState::with_mode(
        DatagramSocket::Sctp(new_descriptor),
        owner.clone(),
        binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.update_soft_opts(|soft| *soft = soft_opts);
    let new_resource = Resource::new_unregistered(state);
    let new_socket = new_resource.as_resource_ref();
    let registry = socket_delivery::current_or_fallback();
    let active = parent_delivery
        .and_then(|id| registry.active_mode(id))
        .unwrap_or(ActiveMode::Passive);
    let delivery = if active.is_active()
        && let Some(owner) = owner.clone()
    {
        match registry.register(owner, new_socket.clone(), SocketKind::Sctp) {
            Some(delivery) => Some(delivery),
            None => return selected_open_raise(call, ExceptionSpec::Badarg),
        }
    } else {
        None
    };
    let prepared = PreparedSelectedSctpOpen {
        resource: Some(new_resource),
        socket: new_socket.clone(),
        delivery,
        owner,
        active,
        notify_passive: false,
        registry,
        handle,
    };
    let outcome = match call.return_built(args, &[], move |builder| {
        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
        let socket = builder.resource(new_socket)?;
        let result = builder.tuple(&[ok, socket])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_open_raise(call, selected_sctp_error_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        prepared.commit();
    }
    outcome
}

// ---------------------------------------------------------------------------
// gen_sctp:error_string/1
// ---------------------------------------------------------------------------

/// The SCTP protocol error-cause strings, indexed by cause code.
///
/// OTP: `lib/kernel/src/gen_sctp.erl:error_string/1`.
const ERROR_STRINGS: &[&str] = &[
    "ok",
    "Invalid Stream Identifier",
    "Missing Mandatory Parameter",
    "Stale Cookie Error",
    "Out of Resource",
    "Unresolvable Address",
    "Unrecognized Chunk Type",
    "Invalid Mandatory Parameter",
    "Unrecognized Parameters",
    "No User Data",
    "Cookie Received While Shutting Down",
    "Restart of an Association with New Addresses",
    "User Initiated Abort",
    "Protocol Violation",
];

/// `gen_sctp:error_string(N) -> ok | string() | unknown_error`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:error_string/1`. `0` answers the atom
/// `ok`, `1..13` answer the RFC 4960 cause text, and every other integer
/// answers `unknown_error`.
fn selected_sctp_error_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one gen_sctp:error_string/1 terminal")
}

fn selected_sctp_error_install_failure(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "error_string", arity = 1, cost = 2)]
pub fn bif_sctp_error_string_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let code = match args.with_term_ref(0, |value| value.integer_sign_magnitude()) {
        Ok(Ok(code)) => code,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_sctp_error_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_sctp_error_raise(call, ExceptionSpec::RustPanic),
    };
    let result = match code {
        RegionSetIntegerSignMagnitude::Nonnegative(0) => Some("ok"),
        RegionSetIntegerSignMagnitude::Nonnegative(number) => usize::try_from(number)
            .ok()
            .and_then(|index| ERROR_STRINGS.get(index))
            .copied(),
        RegionSetIntegerSignMagnitude::Negative(_)
        | RegionSetIntegerSignMagnitude::PositiveOverflow
        | RegionSetIntegerSignMagnitude::NegativeOverflow => None,
        RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger => {
            return selected_sctp_error_raise(call, ExceptionSpec::Badarg);
        }
    };
    match result {
        Some("ok") => call
            .return_atom(args, erly_symbols::Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_sctp_error_raise(call, selected_sctp_error_install_failure(failure))
            }),
        Some(text) => call
            .return_built(args, &[], move |builder| {
                let mut list = builder.nil()?;
                for byte in text.as_bytes().iter().rev().copied() {
                    let head = builder.small(i64::from(byte))?;
                    list = builder.cons(head, list)?;
                }
                builder.select(list)
            })
            .unwrap_or_else(|failure| {
                selected_sctp_error_raise(call, selected_sctp_error_install_failure(failure))
            }),
        None => call
            .return_atom(args, erly_symbols::Atom::known("unknown_error"))
            .unwrap_or_else(|failure| {
                selected_sctp_error_raise(call, selected_sctp_error_install_failure(failure))
            }),
    }
}
