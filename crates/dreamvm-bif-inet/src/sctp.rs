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
//! - `gen_sctp:send/3,4`, `recv/1,2`
//! - `gen_sctp:eof/2`, `abort/2`, `peeloff/2`
//! - `gen_sctp:controlling_process/2` (default composition), `error_string/1`
//!
//! `gen_sctp:connectx_init/3,4,5` is deliberately *not* hosted: it needs
//! `sctp_connectx(3)`'s multi-homed INIT, which has no `socket(2)`-level
//! equivalent, and a single-address approximation would silently establish a
//! different association than the caller asked for. It answers a loud
//! `{error, enotsup}`; the crate scope document records the boundary.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall,
    NativeCallInstallRejection, TermIntegerSignMagnitude, TermRef, TermRefListItem,
    TermRefListVisit, TermRefWalkControl, TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
use dreamvm_resources::socket_delivery::{
    self, ActiveMode, SctpAddrState, SctpAssocState, SctpEvent, SctpMsgFlag, SctpPayload,
    SctpSndRcvInfo, SocketKind,
};
use dreamvm_term::Pid;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalBoundedMapField, LexicalTermClass, RegionSetBoundedMapProjection,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::atoms::{atom_error, atom_ok};
use crate::resource::{DatagramSocket, Endpoint, SctpDescriptor};
use crate::sctp_sys as sys;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::trap::trap_io;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io_build};
use crate::udp::UdpSocketState;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::udp::register_udp;

// ---------------------------------------------------------------------------
// Small term helpers
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static atom is valid UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok_tuple(value: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), value])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), reason])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn error_atom(name: &str) -> Term {
    error_tuple(atom(name))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::error(atom("badarg"))
}

/// Map an OS error onto the POSIX atom OTP's inet driver reports
/// (`erl_errno_id`), shared with the modern `socket` host.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn io_reason(error: &std::io::Error) -> Term {
    Term::atom(io_reason_atom(error))
}

fn io_reason_atom(error: &std::io::Error) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(crate::socket_nif::io_reason(error).as_bytes())
        .expect("POSIX reason is a valid atom")
}

enum SctpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sctp_trap_reply_to_term(reply: SctpTrapReply) -> Term {
    match reply {
        SctpTrapReply::Atom(value) => Term::atom(value),
        SctpTrapReply::Error(reason) => error_tuple(Term::atom(reason)),
        SctpTrapReply::Recv { message, list_mode } => recv_reply(message, list_mode),
        SctpTrapReply::Assoc(event) => assoc_result(event),
        SctpTrapReply::Unexpected { message, list_mode } => {
            error_tuple(unwrap_ok(recv_reply(message, list_mode)))
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl crate::trap::IntoTrapResult for SctpTrapReply {
    fn into_trap_term(self) -> Term {
        sctp_trap_reply_to_term(self)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_sctp_trap_reply(
    reply: SctpTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match reply {
        SctpTrapReply::Atom(value) => builder.atom(value)?,
        SctpTrapReply::Error(reason) => crate::selected_build::error(builder, reason)?,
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            let data = crate::selected_build::bytes(builder, &data, !list_mode)?;
            crate::selected_build::tuple(builder, &[address, port, ancillary, data])
        }
        DecodedPayload::Event(event) if event.is_error() => {
            let address = crate::udp::encode_port_peer_pub(&Endpoint::Inet(message.from));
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

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_atom<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: &'static str,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    builder.atom(erly_symbols::Atom::known(name))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_list<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    values: &[NativeBuilt<'build>],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for value in values.iter().rev() {
        list = builder.cons(*value, list)?;
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_charlist<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in bytes.iter().rev() {
        let head = builder.small(i64::from(*byte))?;
        list = builder.cons(head, list)?;
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_ip<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    ip: IpAddr,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(if ip.is_ipv4() { 4 } else { 8 })
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    match ip {
        IpAddr::V4(address) => {
            for octet in address.octets() {
                fields.push(builder.small(i64::from(octet))?);
            }
        }
        IpAddr::V6(address) => {
            for segment in address.segments() {
                fields.push(builder.small(i64::from(segment))?);
            }
        }
    }
    builder.tuple(&fields)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_info<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    info: SctpSndRcvInfo,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut flags = Vec::new();
    flags
        .try_reserve_exact(info.flags.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for flag in info.flags {
        let name = match flag {
            SctpMsgFlag::Unordered => "unordered",
            SctpMsgFlag::AddrOver => "addr_over",
            SctpMsgFlag::Abort => "abort",
            SctpMsgFlag::Eof => "eof",
        };
        flags.push(native_sctp_atom(builder, name)?);
    }
    let tag = native_sctp_atom(builder, "sctp_sndrcvinfo")?;
    let stream = builder.small(i64::from(info.stream))?;
    let ssn = builder.small(i64::from(info.ssn))?;
    let flags = native_sctp_list(builder, &flags)?;
    let ppid = builder.small(i64::from(info.ppid))?;
    let context = builder.small(i64::from(info.context))?;
    let timetolive = builder.small(i64::from(info.timetolive))?;
    let tsn = builder.small(i64::from(info.tsn))?;
    let cumtsn = builder.small(i64::from(info.cumtsn))?;
    let assoc_id = builder.small(i64::from(info.assoc_id))?;
    builder.tuple(&[
        tag, stream, ssn, flags, ppid, context, timetolive, tsn, cumtsn, assoc_id,
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_sctp_event<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    event: SctpEvent,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match event {
        SctpEvent::AssocChange {
            state,
            error,
            outbound_streams,
            inbound_streams,
            assoc_id,
        } => {
            let tag = native_sctp_atom(builder, "sctp_assoc_change")?;
            let state = native_sctp_atom(
                builder,
                match state {
                    SctpAssocState::CommUp => "comm_up",
                    SctpAssocState::CommLost => "comm_lost",
                    SctpAssocState::Restart => "restart",
                    SctpAssocState::ShutdownComp => "shutdown_comp",
                    SctpAssocState::CantAssoc => "cant_assoc",
                },
            )?;
            let error = builder.small(i64::from(error))?;
            let outbound_streams = builder.small(i64::from(outbound_streams))?;
            let inbound_streams = builder.small(i64::from(inbound_streams))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[
                tag,
                state,
                error,
                outbound_streams,
                inbound_streams,
                assoc_id,
            ])
        }
        SctpEvent::PaddrChange {
            addr,
            state,
            error,
            assoc_id,
        } => {
            let tag = native_sctp_atom(builder, "sctp_paddr_change")?;
            let address = match addr {
                Some(address) => {
                    let ip = native_sctp_ip(builder, address.ip())?;
                    let port = builder.small(i64::from(address.port()))?;
                    builder.tuple(&[ip, port])?
                }
                None => builder.nil()?,
            };
            let state = native_sctp_atom(
                builder,
                match state {
                    SctpAddrState::Available => "addr_available",
                    SctpAddrState::Unreachable => "addr_unreachable",
                    SctpAddrState::Removed => "addr_removed",
                    SctpAddrState::Added => "addr_added",
                    SctpAddrState::MadePrim => "addr_made_prim",
                    SctpAddrState::Confirmed => "addr_confirmed",
                },
            )?;
            let error = builder.small(i64::from(error))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, address, state, error, assoc_id])
        }
        SctpEvent::SendFailed {
            data_sent,
            error,
            info,
            assoc_id,
            data,
        } => {
            let tag = native_sctp_atom(builder, "sctp_send_failed")?;
            let data_sent = native_sctp_atom(builder, if data_sent { "true" } else { "false" })?;
            let error = builder.small(i64::from(error))?;
            let info = native_sctp_info(builder, info)?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let data = builder.binary(data)?;
            builder.tuple(&[tag, data_sent, error, info, assoc_id, data])
        }
        SctpEvent::RemoteError {
            error,
            assoc_id,
            causes,
        } => {
            let tag = native_sctp_atom(builder, "sctp_remote_error")?;
            let error = builder.small(i64::from(error))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(causes.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for cause in causes {
                values.push(builder.small(i64::from(cause))?);
            }
            let causes = native_sctp_list(builder, &values)?;
            builder.tuple(&[tag, error, assoc_id, causes])
        }
        SctpEvent::ShutdownEvent { assoc_id } => {
            let tag = native_sctp_atom(builder, "sctp_shutdown_event")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, assoc_id])
        }
        SctpEvent::AdaptationEvent {
            adaptation_ind,
            assoc_id,
        } => {
            let tag = native_sctp_atom(builder, "sctp_adaptation_event")?;
            let adaptation_ind = builder.small(i64::from(adaptation_ind))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, adaptation_ind, assoc_id])
        }
        SctpEvent::PdapiEvent { assoc_id } => {
            let tag = native_sctp_atom(builder, "sctp_pdapi_event")?;
            let reason = native_sctp_atom(builder, "partial_delivery_aborted")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, reason, assoc_id])
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        infos.push(native_sctp_info(builder, info)?);
    }
    let ancillary = native_sctp_list(builder, &infos)?;
    let inner = match message.payload {
        DecodedPayload::Data(data) => {
            let address = native_sctp_ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let data = if list_mode {
                native_sctp_charlist(builder, &data)?
            } else {
                builder.binary(data)?
            };
            builder.tuple(&[address, port, ancillary, data])?
        }
        DecodedPayload::Event(event) if event.is_error() => {
            let bytes = crate::udp::encode_port_peer_pub(&Endpoint::Inet(message.from));
            let address = native_sctp_charlist(builder, &bytes)?;
            let event = native_sctp_event(builder, event)?;
            builder.tuple(&[address, ancillary, event])?
        }
        DecodedPayload::Event(event) => {
            let address = native_sctp_ip(builder, message.from.ip())?;
            let port = builder.small(i64::from(message.from.port()))?;
            let event = native_sctp_event(builder, event)?;
            builder.tuple(&[address, port, ancillary, event])?
        }
    };
    Ok((inner, is_error))
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn build_sctp_native_connect(
    reply: SctpTrapReply,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let result = match reply {
        SctpTrapReply::Atom(atom) => builder.atom(atom)?,
        SctpTrapReply::Error(reason) => {
            let error = native_sctp_atom(builder, "error")?;
            let reason = builder.atom(reason)?;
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
            let event = native_sctp_event(builder, event)?;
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
    let res = crate::udp::lookup_udp_pub(rref)?;
    let is_sctp = res
        .with_value(|us| matches!(&*us.clone_inner().sock_handle, DatagramSocket::Sctp(_)))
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
    res.with_value(|us| us.clone_inner().sock_handle).ok()
}

/// Whether a `setopts` / `getopts` entry names an option in the `sctp_*`
/// family, in either the bare-atom or `{Name, Value}` form.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn is_sctp_option_name(entry: &Term) -> bool {
    let name = match entry.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            _ => return false,
        },
        _ => return false,
    };
    name.starts_with("sctp_")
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
    /// SCTP-level options applied after socket creation, in list order.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    sctp_opts: Vec<Term>,
    #[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_open_opts(opts: &Term) -> Result<OpenOpts, Exception> {
    let mut o = OpenOpts::default();
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                apply_open_opt(head, &mut o)?;
                current = tail;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(o)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_bool(term: &Term) -> Result<bool, Exception> {
    match term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(true),
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(false),
        _ => Err(badarg()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_open_opt(opt: &Term, o: &mut OpenOpts) -> Result<(), Exception> {
    match opt.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "inet" => Ok(()),
            "inet6" => {
                o.inet6 = true;
                Ok(())
            }
            "binary" => {
                o.binary_mode = true;
                Ok(())
            }
            "list" => {
                o.binary_mode = false;
                Ok(())
            }
            // Every other bare atom falls through `inet:sctp_opt/4`'s final
            // clause to `{error, badarg}`, which `gen_sctp:open/1` re-raises.
            _ => Err(badarg()),
        },
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let ReprView::Atom(key) = elems[0].view() else {
                return Err(badarg());
            };
            let value = &elems[1];
            match key.atom().as_str() {
                "ip" | "ifaddr" => {
                    o.bind = crate::udp::parse_ip_addr_pub(value)?;
                    Ok(())
                }
                "port" => {
                    o.port = crate::udp::parse_port_pub(value)?;
                    Ok(())
                }
                "type" => {
                    o.sock_type = match value.view() {
                        ReprView::Atom(a) if a.atom().as_str() == "seqpacket" => {
                            SctpType::SeqPacket
                        }
                        ReprView::Atom(a) if a.atom().as_str() == "stream" => SctpType::Stream,
                        _ => return Err(badarg()),
                    };
                    Ok(())
                }
                "mode" => {
                    o.binary_mode = match value.view() {
                        ReprView::Atom(a) if a.atom().as_str() == "binary" => true,
                        ReprView::Atom(a) if a.atom().as_str() == "list" => false,
                        _ => return Err(badarg()),
                    };
                    Ok(())
                }
                "active" => {
                    let Some(mode) = crate::udp::parse_active_value_pub(value) else {
                        return Err(badarg());
                    };
                    o.active = mode;
                    o.active_notify_passive = matches!(value.view(), ReprView::Int(n) if n <= 0);
                    Ok(())
                }
                "buffer" => {
                    o.buffer = Some(u32::try_from(positive_size(value)?).map_err(|_| badarg())?);
                    Ok(())
                }
                "recbuf" => {
                    o.recbuf = Some(positive_size(value)?);
                    Ok(())
                }
                "sndbuf" => {
                    o.sndbuf = Some(positive_size(value)?);
                    Ok(())
                }
                "priority" => {
                    let ReprView::Int(n) = value.view() else {
                        return Err(badarg());
                    };
                    o.priority = Some(i32::try_from(n).map_err(|_| badarg())?);
                    Ok(())
                }
                "tos" => {
                    o.tos = Some(byte_value(value)?);
                    Ok(())
                }
                "ttl" => {
                    o.ttl = Some(byte_value(value)?);
                    Ok(())
                }
                "dontroute" => {
                    o.dontroute = Some(parse_bool(value)?);
                    Ok(())
                }
                "reuseaddr" => {
                    o.reuseaddr = Some(parse_bool(value)?);
                    Ok(())
                }
                "ipv6_v6only" => {
                    o.ipv6_v6only = Some(parse_bool(value)?);
                    Ok(())
                }
                "linger" => {
                    let ReprView::Tuple(pair) = value.view() else {
                        return Err(badarg());
                    };
                    if pair.len() != 2 {
                        return Err(badarg());
                    }
                    let on = parse_bool(&pair[0])?;
                    let ReprView::Int(secs) = pair[1].view() else {
                        return Err(badarg());
                    };
                    o.linger = Some((on, u32::try_from(secs).map_err(|_| badarg())?));
                    Ok(())
                }
                name if name.starts_with("sctp_") => {
                    // Validated (and applied) against the live descriptor after
                    // creation, so an unsupported record shape fails the open
                    // rather than opening a socket that silently ignored it.
                    o.sctp_opts.push(opt.clone());
                    Ok(())
                }
                name if ACCEPTED_SOFT_NAMES.contains(&name) => Ok(()),
                _ => Err(badarg()),
            }
        }
        _ => Err(badarg()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn positive_size(term: &Term) -> Result<usize, Exception> {
    match term.view() {
        ReprView::Int(n) if n > 0 => Ok(n as usize),
        _ => Err(badarg()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn byte_value(term: &Term) -> Result<u32, Exception> {
    match term.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => Ok(n as u32),
        _ => Err(badarg()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection<T>(
    value: Result<T, RegionSetTermProjectionRejection>,
) -> Result<T, ExceptionSpec> {
    value.map_err(|failure| match failure {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_field<T>(
    term: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<T, ExceptionSpec>,
) -> Result<T, ExceptionSpec> {
    selected_projection(term.with_tuple_element(index, read))?.ok_or(ExceptionSpec::Badarg)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_atom(term: TermRef<'_>) -> Result<erly_symbols::Atom, ExceptionSpec> {
    selected_projection(term.as_atom())?.ok_or(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bool(term: TermRef<'_>) -> Result<bool, ExceptionSpec> {
    match selected_atom(term)?.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_small(term: TermRef<'_>) -> Result<i64, ExceptionSpec> {
    term.as_small().ok_or(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_port(term: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    u16::try_from(selected_small(term)?).map_err(|_| ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        TermRefListVisit::Proper { .. } => Ok(bytes),
        TermRefListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        Some(value @ -32768..=0) => Ok((ActiveMode::Passive, true)),
        Some(value @ 1..=32767) => Ok((ActiveMode::Multi(value as u32), false)),
        _ => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        TermRefListVisit::Proper { .. } => Ok(()),
        TermRefListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// Decode the record fields used by both selected open-time SCTP options and
/// the later send producer, without retaining any resident root.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_sndrcvinfo(term: TermRef<'_>) -> Result<sys::SndRcvInfo, ExceptionSpec> {
    if selected_projection(term.tuple_arity())? != Some(10)
        || selected_field(term, 0, selected_atom)?.as_str() != "sctp_sndrcvinfo"
    {
        return Err(ExceptionSpec::Badarg);
    }
    let number = |index| {
        selected_field(term, index, |value| {
            if value.is_nil() {
                Ok(0)
            } else if selected_projection(value.as_atom())?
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
            TermRefListVisit::Proper { .. } => Ok(flags),
            TermRefListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
            _ => Err(ExceptionSpec::Badarg),
        }
    })?;
    Ok(sys::SndRcvInfo {
        stream: u16::try_from(number(1)?).map_err(|_| ExceptionSpec::Badarg)?,
        ssn: u16::try_from(number(2)?).map_err(|_| ExceptionSpec::Badarg)?,
        flags,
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpInfoFailure {
    Exception(ExceptionSpec),
    RecordField(usize),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_info_field<T>(
    record: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<T, SelectedSctpInfoFailure>,
) -> Result<T, SelectedSctpInfoFailure> {
    selected_projection(record.with_tuple_element(index, read))
        .map_err(SelectedSctpInfoFailure::Exception)?
        .ok_or(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarg))?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_is_undefined(value: TermRef<'_>) -> Result<bool, SelectedSctpInfoFailure> {
    Ok(selected_projection(value.as_atom())
        .map_err(SelectedSctpInfoFailure::Exception)?
        .as_ref()
        .is_some_and(|atom| atom.as_str() == "undefined"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_uint_field(
    value: TermRef<'_>,
    bits: u32,
    field: usize,
) -> Result<(), SelectedSctpInfoFailure> {
    if selected_sctp_is_undefined(value)? {
        return Ok(());
    }
    if selected_projection(value.class()).map_err(SelectedSctpInfoFailure::Exception)?
        != dreamvm_term::LexicalTermClass::Integer
    {
        // prim_inet:type_value_2(uintN, X) evaluates X band Mask.
        return Err(SelectedSctpInfoFailure::Exception(ExceptionSpec::Badarith));
    }
    match value.as_small() {
        Some(number) if number >= 0 && (number as u64) <= ((1_u64 << bits) - 1) => Ok(()),
        _ => Err(SelectedSctpInfoFailure::RecordField(field)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_flags_field(value: TermRef<'_>) -> Result<(), SelectedSctpInfoFailure> {
    if selected_sctp_is_undefined(value)? {
        return Ok(());
    }
    let mut invalid = false;
    let mut projection_failure = None;
    let visit = selected_projection(value.visit_list(65_536, |item| match item {
        TermRefListItem::Element(flag) => {
            let valid = match selected_projection(flag.as_atom()) {
                Ok(atom) => atom.as_ref().is_some_and(|atom| {
                    matches!(atom.as_str(), "unordered" | "addr_over" | "abort" | "eof")
                }),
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
        TermRefListVisit::Proper { .. } => Ok(()),
        TermRefListVisit::Limit { .. } => Err(SelectedSctpInfoFailure::Exception(
            ExceptionSpec::SystemLimit,
        )),
        _ => Err(SelectedSctpInfoFailure::Exception(
            ExceptionSpec::FunctionClause,
        )),
    }
}

/// Validate the selected send record in prim_inet:type_value_record order.
/// Fields ignored by the kernel encoder still require literal undefined.
#[cfg(feature = "term-heap-kernel-migration")]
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
    selected_sctp_info_field(record, 1, |value| selected_sctp_uint_field(value, 16, 2))?;
    selected_sctp_info_field(record, 2, |value| selected_sctp_ignored_field(value, 3))?;
    selected_sctp_info_field(record, 3, selected_sctp_flags_field)?;
    selected_sctp_info_field(record, 4, |value| selected_sctp_uint_field(value, 32, 5))?;
    selected_sctp_info_field(record, 5, |value| selected_sctp_uint_field(value, 32, 6))?;
    selected_sctp_info_field(record, 6, |value| selected_sctp_uint_field(value, 32, 7))?;
    selected_sctp_info_field(record, 7, |value| selected_sctp_ignored_field(value, 8))?;
    selected_sctp_info_field(record, 8, |value| selected_sctp_ignored_field(value, 9))?;
    selected_sctp_info_field(record, 9, |value| selected_sctp_uint_field(value, 32, 10))?;
    selected_sndrcvinfo(record).map_err(SelectedSctpInfoFailure::Exception)
}

/// Collect iodata under the lexical argument root before admitting a host
/// send. The owner walker is iterative, accepts binary improper tails, and
/// refuses cycles without retaining a resident word in the async task.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_iodata(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let walk = selected_projection(value.walk_selected(|event| match event {
        TermRefWalkEvent::Leave { .. } => TermRefWalkControl::Skip,
        TermRefWalkEvent::Enter { edge, value } => {
            let step = match value.class() {
                Ok(dreamvm_term::LexicalTermClass::Nil) => Ok(TermRefWalkControl::Skip),
                Ok(dreamvm_term::LexicalTermClass::ListCell) => Ok(TermRefWalkControl::ListCell),
                Ok(dreamvm_term::LexicalTermClass::Integer)
                    if matches!(edge, TermRefWalkEdge::ListHead) =>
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
                                TermRefWalkControl::Skip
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
                            .map(|()| TermRefWalkControl::Skip)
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
                    TermRefWalkControl::Stop
                }
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        TermRefWalkVisit::Complete { .. } => Ok(bytes),
        TermRefWalkVisit::Cycle { .. } | TermRefWalkVisit::Stopped { .. } => {
            Err(ExceptionSpec::Badarg)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `gen_sctp:open() -> {ok, Socket} | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:open/0`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 0, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_open_0() -> Result<Term, Exception> {
    open_impl(&Term::nil())
}

/// `gen_sctp:open(Port | Opts) -> {ok, Socket} | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:open/1`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 1, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_open_1(arg: Term) -> Result<Term, Exception> {
    match arg.view() {
        ReprView::Int(port) => {
            let port = u16::try_from(port).map_err(|_| badarg())?;
            let opts = Term::cons(
                Term::tuple(vec![atom("port"), Term::int(port as i64)]),
                Term::nil(),
            );
            open_impl(&opts)
        }
        ReprView::Nil | ReprView::Cons(_, _) => open_impl(&arg),
        _ => Err(badarg()),
    }
}

/// `gen_sctp:open(Port, Opts) -> {ok, Socket} | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:open/2`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "open", arity = 2, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_open_2(port_term: Term, opts: Term) -> Result<Term, Exception> {
    let ReprView::Int(port) = port_term.view() else {
        return Err(badarg());
    };
    if !matches!(opts.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(badarg());
    }
    let port = u16::try_from(port).map_err(|_| badarg())?;
    // `open(Port, Opts)` is `open([{port, Port} | Opts])`, so a `{port, _}`
    // later in the list wins -- prepend rather than override.
    let combined = Term::cons(
        Term::tuple(vec![atom("port"), Term::int(port as i64)]),
        opts,
    );
    open_impl(&combined)
}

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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn open_impl(opts: &Term) -> Result<Term, Exception> {
    let handle = crate::udp::tokio_handle_pub()?;
    let o = parse_open_opts(opts)?;

    let bind_ip = if o.inet6 && o.bind == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else {
        o.bind
    };
    let domain = match bind_ip {
        IpAddr::V4(_) => socket2::Domain::IPV4,
        IpAddr::V6(_) => socket2::Domain::IPV6,
    };

    let socket = match socket2::Socket::new(
        domain,
        o.sock_type.socket2(),
        Some(socket2::Protocol::from(sys::IPPROTO_SCTP)),
    ) {
        Ok(socket) => socket,
        Err(error) => return Ok(error_tuple(io_reason(&error))),
    };

    if let Err(error) = apply_open_kernel_opts(&socket, &o) {
        return Ok(error_tuple(io_reason(&error)));
    }
    // The default subscription must be in place before the socket is used:
    // `connect` cannot complete without `#sctp_assoc_change{}` delivery.
    if let Err(error) = sys::set_opt(&socket, sys::SCTP_EVENTS, &default_event_subscribe()) {
        return Ok(error_tuple(io_reason(&error)));
    }
    for opt in &o.sctp_opts {
        match crate::sctp_opts::apply_setopt(&socket, opt) {
            crate::sctp_opts::SetOutcome::Applied => {}
            crate::sctp_opts::SetOutcome::Unsupported => return Err(badarg()),
            crate::sctp_opts::SetOutcome::Invalid => return Err(badarg()),
            crate::sctp_opts::SetOutcome::Failed(error) => {
                return Ok(error_tuple(io_reason(&error)));
            }
        }
    }

    if let Err(error) = socket.bind(&SocketAddr::new(bind_ip, o.port).into()) {
        return Ok(error_tuple(io_reason(&error)));
    }
    if let Err(error) = socket.set_nonblocking(true) {
        return Ok(error_tuple(io_reason(&error)));
    }

    let descriptor = match tokio::io::unix::AsyncFd::new(socket) {
        Ok(io) => SctpDescriptor::new(io),
        Err(error) => return Ok(error_tuple(io_reason(&error))),
    };

    let owner = async_bif::owning_pid_attribution();
    let owner_for_arm = owner.clone();
    let state = UdpSocketState::with_mode(
        DatagramSocket::Sctp(descriptor),
        owner,
        o.binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    // `#sctp_opts.opts` carries `{buffer, ?SCTP_DEF_BUFSZ}` (65536), which is
    // eight times the shared inet default the `SoftOpts` store starts from.
    state.update_soft_opts(|soft| soft.buffer = o.buffer.unwrap_or(SCTP_DEFAULT_BUFFER));
    if let Some(priority) = o.priority {
        state.update_soft_opts(|soft| {
            soft.priority = priority;
            soft.priority_explicit = true;
        });
    }
    let state = Resource::new_unregistered(state);
    let (_key, rref) = register_udp(state);
    let socket_term = Term::resource(rref.clone());

    if o.active.is_active()
        && let Some(owner_pid) = owner_for_arm.clone()
    {
        arm_active_mode(&socket_term, o.active, owner_pid, &handle)?;
    }
    if o.active_notify_passive
        && let Some(owner_pid) = owner_for_arm
    {
        socket_delivery::notify_passive(owner_pid, rref, SocketKind::Sctp);
    }
    Ok(ok_tuple(socket_term))
}

/// Private descriptor and delivery receipt until `{ok, Socket}` is installed.
/// Dropping a failed selected terminal closes the socket and retracts the
/// private delivery without exposing a live ResourceRef in the UDP registry.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PreparedSelectedSctpOpen {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            self.registry.deregister(delivery);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpOpenResult {
    Ready(PreparedSelectedSctpOpen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_open_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected SCTP open installs one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `gen_sctp:close(Socket) -> ok | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:close/1`. A socket that was already closed
/// answers `ok` there (`inet_db:lookup_socket` misses and the clause returns
/// `ok`), so a stale handle is not an error.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "close", arity = 1, cost = 5)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_close_1(socket_term: Term) -> Result<Term, Exception> {
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    if lookup_sctp(rref).is_none() {
        // Not one of ours (or already closed). OTP answers `ok` for a closed
        // socket; a handle that was never an SCTP socket is a `badarg` there
        // because `is_port(S)` fails.
        return match crate::udp::try_udp_close(&socket_term) {
            Some(result) => Ok(result),
            None => Ok(Term::atom(atom_ok())),
        };
    }
    Ok(crate::udp::try_udp_close(&socket_term).unwrap_or_else(|| Term::atom(atom_ok())))
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "close", arity = 1, cost = 5)]
pub fn bif_sctp_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match selected_sctp_resource(args, 0) {
        Ok(resource) => resource,
        Err(exception) => return selected_open_raise(call, exception),
    };
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_open_raise(call, selected_sctp_error_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        crate::udp::close_selected_udp_resource(&resource);
    }
    outcome
}

// ---------------------------------------------------------------------------
// gen_sctp:listen/2
// ---------------------------------------------------------------------------

/// `gen_sctp:listen(Socket, IsServer | Backlog) -> ok | {error, Reason}`
///
/// A `seqpacket` socket takes a boolean; a `stream` socket takes a backlog
/// length. OTP maps both onto `prim_inet:listen/2`, where `true` becomes the
/// default backlog of 5 and `false` becomes 0.
///
/// OTP: `lib/kernel/src/gen_sctp.erl:listen/2` -> `prim_inet:listen/2`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "listen", arity = 2, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_listen_2(socket_term: Term, flag: Term) -> Result<Term, Exception> {
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let backlog = match flag.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => 5,
        ReprView::Atom(a) if a.atom().as_str() == "false" => 0,
        ReprView::Int(n) => i32::try_from(n).map_err(|_| badarg())?,
        _ => return Err(badarg()),
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(error_atom("closed"));
    };
    let Some(socket) = descriptor(&res) else {
        return Ok(error_atom("closed"));
    };
    let Some(descriptor) = as_sctp(&socket) else {
        return Ok(error_atom("einval"));
    };
    match socket2::SockRef::from(descriptor.socket()).listen(backlog) {
        Ok(()) => Ok(Term::atom(atom_ok())),
        Err(error) => Ok(error_tuple(io_reason(&error))),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
    if let Err(error) = socket2::SockRef::from(descriptor.socket()).listen(backlog) {
        return selected_sctp_listen_error(call, args, io_reason_atom(&error));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            crate::udp::close_selected_udp_resource(&resource);
            return selected_open_raise(call, selected_sctp_error_install_failure(failure));
        }
    };
    if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        crate::udp::close_selected_udp_resource(&resource);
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

/// Build the `{ok, {FromIP, FromPort, AncData, Data}}` reply for a passive
/// receive, or the `{error, {AddrBytes, AncData, Event}}` an error notification
/// produces.
///
/// The error shape is OTP's: `sctp_parse_async_event` overwrites the memoised
/// `ok` with `error`, and `prim_inet:recvfrom0`'s `Error={error, _}` clause
/// forwards the whole term untouched -- including the raw address byte list the
/// driver put in front, which never gets decoded on that path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_reply(message: DecodedMessage, list_mode: bool) -> Term {
    let mut atom_fn = |name: &str| atom(name);
    let ancillary = message
        .ancillary
        .iter()
        .rev()
        .fold(Term::nil(), |tail, info| {
            Term::cons(
                socket_delivery::sctp_sndrcvinfo_term(info, &mut atom_fn),
                tail,
            )
        });
    match message.payload {
        DecodedPayload::Data(data) => {
            let payload = if list_mode {
                bytes_to_charlist(&data)
            } else {
                Term::binary(data)
            };
            ok_tuple(Term::tuple(vec![
                ip_to_term(message.from.ip()),
                Term::int(message.from.port() as i64),
                ancillary,
                payload,
            ]))
        }
        DecodedPayload::Event(event) => {
            let event_term = socket_delivery::sctp_event_term(&event, &mut atom_fn);
            if event.is_error() {
                let addr_bytes = crate::udp::encode_port_peer_pub(&Endpoint::Inet(message.from));
                error_tuple(Term::tuple(vec![
                    bytes_to_charlist(&addr_bytes),
                    ancillary,
                    event_term,
                ]))
            } else {
                ok_tuple(Term::tuple(vec![
                    ip_to_term(message.from.ip()),
                    Term::int(message.from.port() as i64),
                    ancillary,
                    event_term,
                ]))
            }
        }
    }
}

/// The `{A,B,C,D}` / `{S0,..,S7}` tuple `inet` reports for an address.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ip_to_term(ip: IpAddr) -> Term {
    match ip {
        IpAddr::V4(v4) => Term::tuple(
            v4.octets()
                .iter()
                .map(|&o| Term::int(o as i64))
                .collect::<Vec<_>>(),
        ),
        IpAddr::V6(v6) => Term::tuple(
            v6.segments()
                .iter()
                .map(|&s| Term::int(s as i64))
                .collect::<Vec<_>>(),
        ),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bytes_to_charlist(data: &[u8]) -> Term {
    data.iter().rev().fold(Term::nil(), |tail, &byte| {
        Term::cons(Term::int(byte as i64), tail)
    })
}

// ---------------------------------------------------------------------------
// gen_sctp:recv/1,2
// ---------------------------------------------------------------------------

/// `gen_sctp:recv(Socket) -> {ok, {FromIP, FromPort, AncData, Data}} | {error, _}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:recv/1`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "recv", arity = 1, cost = 25)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_recv_1(socket_term: Term) -> Result<NativeOutcome, Exception> {
    recv_impl(socket_term, None)
}

/// `gen_sctp:recv(Socket, Timeout) -> {ok, {FromIP, FromPort, AncData, Data}} | {error, _}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:recv/2`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "recv", arity = 2, cost = 25)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_recv_2(socket_term: Term, timeout: Term) -> Result<NativeOutcome, Exception> {
    let timeout = match timeout.view() {
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        ReprView::Int(n) if (0..0xffff_ffff).contains(&n) => Some(n as u64),
        // `prim_inet:recvfrom/3` answers `{error, einval}` for any other value.
        _ => return Ok(NativeOutcome::Return(error_atom("einval"))),
    };
    recv_impl(socket_term, timeout)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_impl(socket_term: Term, timeout_ms: Option<u64>) -> Result<NativeOutcome, Exception> {
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let Some(res) = lookup_sctp(rref) else {
        // A handle that used to be a live socket reads as closed; anything else
        // never went through `gen_sctp:open` and is a `badarg` under OTP's
        // `is_port(S)` guard.
        return Ok(NativeOutcome::Return(error_atom("closed")));
    };
    let (inner, list_mode) = res
        .with_value(|us| (us.clone_inner(), !us.binary_mode()))
        .map_err(|_| badarg())?;

    trap_io(
        async move {
            let Some(descriptor) = as_sctp(&inner.sock_handle) else {
                return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
            };
            // `descriptor` borrows a socket this future cloned out of the resource,
            // so the association stays open no matter what the registry does:
            // without racing the close signal, a `gen_sctp:close/1` from another
            // process would leave this receive parked on an fd no BEAM process can
            // reach again, where OTP answers `{error, closed}`. Arm before reading
            // the closed flag so a close landing in the gap is not missed by both.
            let closed = inner.shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.is_closed() {
                return SctpTrapReply::Error(erly_symbols::Atom::known("closed"));
            }
            let receive = async {
                loop {
                    match recv_one(descriptor).await {
                        Ok(Some(message)) => return SctpTrapReply::Recv { message, list_mode },
                        Ok(None) => continue,
                        Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
                    }
                }
            };
            let raced = async {
                tokio::select! {
                    term = receive => term,
                    () = &mut closed => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
                }
            };
            match timeout_ms {
                None => raced.await,
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), raced).await {
                    Ok(term) => term,
                    Err(_elapsed) => SctpTrapReply::Error(erly_symbols::Atom::known("timeout")),
                },
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        sctp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_sctp_trap_reply,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpRecvIo {
    Message {
        message: DecodedMessage,
        list_mode: bool,
    },
    Error(erly_symbols::Atom),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSctpRecvResume(SelectedSctpRecvIo);

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_recv_resume(io: SelectedSctpRecvIo) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedSctpRecvResume(io))
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
    // The trap future owns only host state. Dropping it closes this cancellation
    // channel before it can consume a message after the caller has gone away.
    let (cancel_sender, cancel_receiver) = tokio::sync::oneshot::channel::<()>();
    match trap_io_build(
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
                _ = cancel_receiver => SelectedSctpRecvIo::Error(erly_symbols::Atom::known("closed")),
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        let waker = registry.waker();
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
            let list = !inner.binary_mode.load(std::sync::atomic::Ordering::Relaxed);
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

/// Register (once) and arm the socket's active-mode delivery.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn arm_active_mode(
    socket_term: &Term,
    mode: ActiveMode,
    owner: Pid,
    handle: &tokio::runtime::Handle,
) -> Result<(), Exception> {
    let ReprView::Resource(rref) = socket_term.view() else {
        return Ok(());
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(());
    };
    let registry = socket_delivery::current_or_fallback();
    let (existing, inner) = res
        .with_value(|us| (us.delivery_id(), us.clone_inner()))
        .map_err(|_| badarg())?;
    if let Some(id) = existing {
        registry.arm(id, mode, owner, None);
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let id = registry
        .register(owner.clone(), rref.clone(), SocketKind::Sctp)
        .ok_or_else(badarg)?;
    registry.arm(id, mode, owner, Some(rx));
    spawn_sctp_reader(inner, tx, registry, id, handle);
    res.with_value(|us| us.set_delivery_id(id))
        .map_err(|_| badarg())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// gen_sctp:connect/3,4,5 and connect_init/3,4,5
// ---------------------------------------------------------------------------

/// The peer leaves the lexical process borrow as either an IP socket address
/// or a host name to resolve on the asynchronous host lane.
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpConnectTarget {
    Direct(SocketAddr, bool),
    Name(String, u16),
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpConnectTargetHost {
    Ip(IpAddr),
    Name(String),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_service(term: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    if let Some(number) = term.as_small() {
        return u16::try_from(number).map_err(|_| ExceptionSpec::Badarg);
    }
    let name = selected_atom(term)?;
    crate::net_nif::selected_named_service_port(name.as_str(), "sctp").ok_or(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
    let address = address.unwrap_or_else(|| {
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
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSctpConnectOption {
    Sctp(crate::sctp_opts::SelectedOpenOption),
    Kernel(OpenOpts),
    Active(crate::tcp::ParsedActiveOpt),
    Binary(bool),
    Buffer(u32),
    SoftOnly,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        TermRefListVisit::Proper { .. } => Ok(output),
        TermRefListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn apply_selected_sctp_connect_option(
    socket: &Resource<UdpSocketState>,
    resource: &dreamvm_term::ResourceRef,
    option: SelectedSctpConnectOption,
    handle: &tokio::runtime::Handle,
    registry: &Arc<SocketDeliveryRegistry>,
) -> Result<(), erly_symbols::Atom> {
    let (inner, delivery_id, owner) = socket
        .with_value(|state| (state.clone_inner(), state.delivery_id(), state.owner()))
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
            let owner = owner.ok_or(erly_symbols::Atom::known("einval"))?;
            let current = delivery_id
                .and_then(|id| registry.active_mode(id))
                .unwrap_or(ActiveMode::Passive);
            let (mode, notify_passive) = crate::tcp::transition_active_mode(current, update)
                .map_err(|()| erly_symbols::Atom::known("einval"))?;
            if let Some(id) = delivery_id {
                if !registry.arm(id, mode, owner.clone(), None) {
                    return Err(erly_symbols::Atom::known("closed"));
                }
                inner.arm_budget(mode);
            } else if mode.is_active() {
                let id = registry
                    .register(owner.clone(), resource.clone(), SocketKind::Sctp)
                    .ok_or(erly_symbols::Atom::known("einval"))?;
                // Stamp the live resource before arming or spawning. Close then
                // always knows the registration to retract.
                if socket
                    .with_value(|state| state.set_delivery_id(id))
                    .is_err()
                {
                    registry.deregister(id);
                    return Err(erly_symbols::Atom::known("closed"));
                }
                let (tx, rx) = std::sync::mpsc::channel();
                if !registry.arm(id, mode, owner.clone(), Some(rx)) {
                    registry.deregister(id);
                    return Err(erly_symbols::Atom::known("closed"));
                }
                inner.arm_budget(mode);
                spawn_sctp_reader(inner.clone(), tx, Arc::clone(registry), id, handle);
            }
            if notify_passive {
                registry.notify_passive(owner, resource.clone(), SocketKind::Sctp);
            }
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_connect_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: SctpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        build_sctp_native_connect(reply, builder)
    })
    .unwrap_or_else(|failure| {
        selected_open_raise(call, selected_sctp_error_install_failure(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
async fn selected_sctp_connect_host(
    socket: Resource<UdpSocketState>,
    resource: dreamvm_term::ResourceRef,
    inner: crate::udp::UdpInner,
    registry: Arc<SocketDeliveryRegistry>,
    handle: tokio::runtime::Handle,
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
            apply_selected_sctp_connect_option(&socket, &resource, option, &handle, &registry)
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 3, cost = 40)]
pub fn bif_sctp_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, true, 2, None, true)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 4, cost = 40)]
pub fn bif_sctp_connect_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_four(call, args, true)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 5, cost = 40)]
pub fn bif_sctp_connect_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, false, 3, Some(4), true)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 3, cost = 30)]
pub fn bif_sctp_connect_init_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, true, 2, None, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 4, cost = 30)]
pub fn bif_sctp_connect_init_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_four(call, args, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 5, cost = 30)]
pub fn bif_sctp_connect_init_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_connect_entry(call, args, false, 3, Some(4), false)
}

/// Parse a destination given either as `(Addr, Port)` or as a `sockaddr` map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn connect_target(addr: &Term, port: &Term) -> Result<SocketAddr, Exception> {
    let ip = crate::udp::parse_ip_addr_pub(addr)?;
    let port = crate::udp::parse_port_pub(port)?;
    Ok(SocketAddr::new(ip, port))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_map_target(map: &Term) -> Option<SocketAddr> {
    let ReprView::Map(entries) = map.view() else {
        return None;
    };
    let field = |name: &str| {
        entries.iter().find_map(|(key, value)| {
            matches!(key.view(), ReprView::Atom(a) if a.atom().as_str() == name)
                .then(|| value.clone())
        })
    };
    let ip = crate::udp::parse_ip_addr_pub(&field("addr")?).ok()?;
    let port = crate::udp::parse_port_pub(&field("port")?).ok()?;
    Some(SocketAddr::new(ip, port))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_timeout(term: &Term) -> Option<Option<u64>> {
    match term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => Some(None),
        ReprView::Int(n) if n >= 0 => Some(Some(n as u64)),
        _ => None,
    }
}

/// `gen_sctp:connect(Socket, SockAddr, Opts)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 3, cost = 40)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_3(
    socket_term: Term,
    sockaddr: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    let Some(target) = sockaddr_map_target(&sockaddr) else {
        return Err(badarg());
    };
    connect_impl(socket_term, target, opts, None, true)
}

/// `gen_sctp:connect(Socket, SockAddr, Opts, Timeout)` and
/// `gen_sctp:connect(Socket, Addr, Port, Opts)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 4, cost = 40)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_4(
    socket_term: Term,
    second: Term,
    third: Term,
    fourth: Term,
) -> Result<NativeOutcome, Exception> {
    if let Some(target) = sockaddr_map_target(&second) {
        let Some(timeout) = parse_timeout(&fourth) else {
            return Err(badarg());
        };
        return connect_impl(socket_term, target, third, timeout, true);
    }
    let target = connect_target(&second, &third)?;
    connect_impl(socket_term, target, fourth, None, true)
}

/// `gen_sctp:connect(Socket, Addr, Port, Opts, Timeout)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect", arity = 5, cost = 40)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_5(
    socket_term: Term,
    addr: Term,
    port: Term,
    opts: Term,
    timeout: Term,
) -> Result<NativeOutcome, Exception> {
    let target = connect_target(&addr, &port)?;
    let Some(timeout) = parse_timeout(&timeout) else {
        return Err(badarg());
    };
    connect_impl(socket_term, target, opts, timeout, true)
}

/// `gen_sctp:connect_init(Socket, SockAddr, Opts)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 3, cost = 30)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_init_3(
    socket_term: Term,
    sockaddr: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    let Some(target) = sockaddr_map_target(&sockaddr) else {
        return Err(badarg());
    };
    connect_impl(socket_term, target, opts, None, false)
}

/// `gen_sctp:connect_init(Socket, SockAddr, Opts, Timeout)` and
/// `gen_sctp:connect_init(Socket, Addr, Port, Opts)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 4, cost = 30)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_init_4(
    socket_term: Term,
    second: Term,
    third: Term,
    fourth: Term,
) -> Result<NativeOutcome, Exception> {
    if let Some(target) = sockaddr_map_target(&second) {
        let Some(_timeout) = parse_timeout(&fourth) else {
            return Err(badarg());
        };
        return connect_impl(socket_term, target, third, None, false);
    }
    let target = connect_target(&second, &third)?;
    connect_impl(socket_term, target, fourth, None, false)
}

/// `gen_sctp:connect_init(Socket, Addr, Port, Opts, Timeout)`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connect_init", arity = 5, cost = 30)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connect_init_5(
    socket_term: Term,
    addr: Term,
    port: Term,
    opts: Term,
    timeout: Term,
) -> Result<NativeOutcome, Exception> {
    let target = connect_target(&addr, &port)?;
    if parse_timeout(&timeout).is_none() {
        return Err(badarg());
    }
    connect_impl(socket_term, target, opts, None, false)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn connect_impl(
    socket_term: Term,
    target: SocketAddr,
    opts: Term,
    timeout_ms: Option<u64>,
    wait_for_assoc: bool,
) -> Result<NativeOutcome, Exception> {
    if !matches!(opts.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(badarg());
    }
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(NativeOutcome::Return(error_atom("closed")));
    };
    let (socket, active, list_mode) = res
        .with_value(|us| {
            (
                us.clone_inner().sock_handle,
                us.delivery_id()
                    .and_then(socket_delivery::active_mode)
                    .unwrap_or(ActiveMode::Passive),
                !us.binary_mode(),
            )
        })
        .map_err(|_| badarg())?;
    let Some(descriptor) = as_sctp(&socket) else {
        return Ok(NativeOutcome::Return(error_atom("einval")));
    };

    // `inet_sctp:connect/5` applies the option list to the socket first, so an
    // `{sctp_initmsg, _}` in `Opts` shapes the INIT this connect sends.
    let mut current = &opts;
    while let ReprView::Cons(head, tail) = current.view() {
        match crate::sctp_opts::apply_setopt(descriptor.socket(), head) {
            crate::sctp_opts::SetOutcome::Applied => {}
            crate::sctp_opts::SetOutcome::Unsupported | crate::sctp_opts::SetOutcome::Invalid => {
                return Ok(NativeOutcome::Return(error_atom("einval")));
            }
            crate::sctp_opts::SetOutcome::Failed(error) => {
                return Ok(NativeOutcome::Return(error_tuple(io_reason(&error))));
            }
        }
        current = tail;
    }

    // Park the pending connect BEFORE `connect(2)` so an armed reader cannot
    // race ahead of the registration and deliver `comm_up` to the mailbox.
    let waiter = if wait_for_assoc && active.is_active() {
        match descriptor.park_pending_connect(target) {
            Ok((receipt, receiver)) => Some((
                PendingConnectClaim {
                    socket: Arc::clone(&socket),
                    receipt,
                },
                receiver,
            )),
            Err(()) => return Err(badarg()),
        }
    } else {
        None
    };

    let connect_result = socket2::SockRef::from(descriptor.socket()).connect(&target.into());
    match connect_result {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => {}
        Err(error) => {
            drop(waiter);
            return Ok(NativeOutcome::Return(error_tuple(io_reason(&error))));
        }
    }

    if !wait_for_assoc {
        // `connect_init` returns as soon as the INIT is on its way; the
        // association notification reaches the caller through the socket.
        return Ok(NativeOutcome::Return(Term::atom(atom_ok())));
    }

    let socket = Arc::clone(&socket);
    trap_io(
        async move {
            let Some(descriptor) = as_sctp(&socket) else {
                return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
            };
            let wait = async {
                match waiter {
                    // Active socket: the reader hands over the notification.
                    Some((_claim, rx)) => match rx.await {
                        Ok(event) => SctpTrapReply::Assoc(event),
                        Err(_) => SctpTrapReply::Error(erly_symbols::Atom::known("closed")),
                    },
                    // Passive socket: read it here, exactly as
                    // `inet_sctp:connect_get_assoc/5` calls `recv/2`.
                    None => loop {
                        match recv_one(descriptor).await {
                            Ok(Some(message))
                                if matches!(
                                    &message.payload,
                                    DecodedPayload::Event(SctpEvent::AssocChange { .. })
                                ) =>
                            {
                                let DecodedPayload::Event(event) = message.payload else {
                                    unreachable!("guard selected the association event")
                                };
                                return SctpTrapReply::Assoc(event);
                            }
                            // Any other message is an error for connect, which is
                            // what OTP returns from `connect_get_assoc`.
                            Ok(Some(message)) => {
                                return SctpTrapReply::Unexpected { message, list_mode };
                            }
                            Ok(None) => continue,
                            Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
                        }
                    },
                }
            };
            let outcome = match timeout_ms {
                None => wait.await,
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), wait).await {
                    Ok(term) => term,
                    Err(_elapsed) => SctpTrapReply::Error(erly_symbols::Atom::known("timeout")),
                },
            };
            outcome
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        sctp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_sctp_trap_reply,
    )
}

/// `{ok, Ev}` for `comm_up`, `{error, Ev}` for every other state.
///
/// OTP: `inet_sctp:connect_get_assoc/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assoc_result(event: SctpEvent) -> Term {
    let mut atom_fn = |name: &str| atom(name);
    let term = socket_delivery::sctp_event_term(&event, &mut atom_fn);
    let up = matches!(
        event,
        SctpEvent::AssocChange {
            state: SctpAssocState::CommUp,
            ..
        }
    );
    if up {
        ok_tuple(term)
    } else {
        error_tuple(term)
    }
}

/// Strip the `ok` wrapper from a `recv_reply` so `connect` can re-tag it as an
/// error, matching `connect_get_assoc`'s `{ok, Msg} -> {error, Msg}` clause.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn unwrap_ok(reply: Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        _ => reply,
    }
}

// ---------------------------------------------------------------------------
// gen_sctp:send/3,4, eof/2, abort/2
// ---------------------------------------------------------------------------

/// Read an association id from an integer or an `#sctp_assoc_change{}` record.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assoc_id_of(term: &Term) -> Option<i32> {
    match term.view() {
        ReprView::Int(n) => i32::try_from(n).ok(),
        ReprView::Tuple(elems)
            if elems.len() == 6
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "sctp_assoc_change") =>
        {
            match elems[5].view() {
                ReprView::Int(n) => i32::try_from(n).ok(),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSctpSendResume(SctpTrapReply);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedSctpSendResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build_sctp_trap_reply(self.0, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_send_resume(reply: SctpTrapReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedSctpSendResume(reply))
}

/// prim_inet:type_value_record throws this exact source-backed type reason.
/// The original record is a builder argument root, so GC may rewrite it while
/// the error term is built without copying or exposing a resident word.
#[cfg(feature = "term-heap-kernel-migration")]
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
        let uint16_default = native_sctp_list(builder, &[uint16, zero])?;
        let uint32_default = native_sctp_list(builder, &[uint32, zero])?;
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
        let enum_pairs = native_sctp_list(builder, &enum_pairs)?;
        let bitenum = native_sctp_atom(builder, "bitenumlist")?;
        let bitenum_type = builder.tuple(&[bitenum, enum_pairs, uint16])?;
        let flags_type = native_sctp_list(builder, &[bitenum_type, empty])?;
        let assoc = native_sctp_atom(builder, "sctp_assoc_id")?;
        let assoc_default = native_sctp_list(builder, &[assoc, zero])?;
        let assoc_type = native_sctp_list(builder, &[assoc_default])?;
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

/// Decode an `#sctp_sndrcvinfo{}` record into the kernel structure.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn sndrcvinfo_from_term(term: &Term) -> Option<sys::SndRcvInfo> {
    let ReprView::Tuple(elems) = term.view() else {
        return None;
    };
    if elems.len() != 10
        || !matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "sctp_sndrcvinfo")
    {
        return None;
    }
    let int_field = |t: &Term| -> Option<u64> {
        match t.view() {
            ReprView::Int(n) if n >= 0 => Some(n as u64),
            // An `undefined` field takes the record's documented default of 0,
            // matching `prim_inet:type_opt_1(sctp_default_send_param)`.
            ReprView::Atom(a) if a.atom().as_str() == "undefined" => Some(0),
            ReprView::Nil => Some(0),
            _ => None,
        }
    };
    let mut flags = 0u16;
    let mut current = elems[3].clone();
    loop {
        match current.view() {
            ReprView::Nil => break,
            // `undefined` in the flags position means "no flags".
            ReprView::Atom(a) if a.atom().as_str() == "undefined" => break,
            ReprView::Cons(head, tail) => {
                let ReprView::Atom(name) = head.view() else {
                    return None;
                };
                flags |= match name.atom().as_str() {
                    "unordered" => sys::SCTP_UNORDERED,
                    "addr_over" => sys::SCTP_ADDR_OVER,
                    "abort" => sys::SCTP_ABORT,
                    "eof" => sys::SCTP_EOF,
                    _ => return None,
                };
                current = tail.clone();
            }
            _ => return None,
        }
    }
    Some(sys::SndRcvInfo {
        stream: u16::try_from(int_field(&elems[1])?).ok()?,
        ssn: u16::try_from(int_field(&elems[2])?).ok()?,
        flags,
        // The driver writes `sock_htonl(ppid)`; the peer reads it back in host
        // order on the far side.
        ppid: u32::try_from(int_field(&elems[4])?).ok()?.to_be(),
        context: u32::try_from(int_field(&elems[5])?).ok()?,
        timetolive: u32::try_from(int_field(&elems[6])?).ok()?,
        tsn: 0,
        cumtsn: 0,
        assoc_id: i32::try_from(int_field(&elems[9])?).ok()?,
    })
}

/// `gen_sctp:send(Socket, SndRcvInfo, Data) -> ok | {error, Reason}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:send/3` -> `inet_sctp:sendmsg/3`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "send", arity = 3, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_send_3(
    socket_term: Term,
    info_term: Term,
    data_term: Term,
) -> Result<NativeOutcome, Exception> {
    let Some(info) = sndrcvinfo_from_term(&info_term) else {
        return Err(badarg());
    };
    let data = crate::tcp::extract_iodata_pub(&data_term)?;
    send_impl(socket_term, info, data)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `gen_sctp:send(Socket, Assoc, Stream, Data) -> ok | {error, Reason}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:send/4` -> `inet_sctp:send/4`, which reads
/// the association's `sctp_default_send_param` and inherits its `flags`,
/// `context`, `ppid`, and `timetolive` before sending.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "send", arity = 4, cost = 20)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_send_4(
    socket_term: Term,
    assoc: Term,
    stream: Term,
    data_term: Term,
) -> Result<NativeOutcome, Exception> {
    let Some(assoc_id) = assoc_id_of(&assoc) else {
        return Err(badarg());
    };
    let ReprView::Int(stream) = stream.view() else {
        return Err(badarg());
    };
    let stream = u16::try_from(stream).map_err(|_| badarg())?;
    let data = crate::tcp::extract_iodata_pub(&data_term)?;

    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(NativeOutcome::Return(error_atom("closed")));
    };
    let socket = res
        .with_value(|us| us.clone_inner().sock_handle)
        .map_err(|_| badarg())?;
    let Some(descriptor) = as_sctp(&socket) else {
        return Ok(NativeOutcome::Return(error_atom("einval")));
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
        ppid: defaults.ppid,
        context: defaults.context,
        timetolive: defaults.timetolive,
        tsn: 0,
        cumtsn: 0,
        assoc_id,
    };
    send_impl(socket_term, info, data)
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    let handle = match socket.with_value(|state| state.clone_inner().sock_handle) {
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
        ppid: defaults.ppid,
        context: defaults.context,
        timetolive: defaults.timetolive,
        tsn: 0,
        cumtsn: 0,
        assoc_id,
    };
    selected_sctp_send_admit(call, args, resource, info, data)
}

/// `gen_sctp:eof(Socket, Assoc) -> ok | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:eof/2` -> a zero-length `sendmsg` whose
/// `#sctp_sndrcvinfo.flags` is `[eof]`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "eof", arity = 2, cost = 15)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_eof_2(socket_term: Term, assoc: Term) -> Result<NativeOutcome, Exception> {
    eof_or_abort(socket_term, assoc, sys::SCTP_EOF)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "eof", arity = 2, cost = 15)]
pub fn bif_sctp_eof_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_eof_or_abort(call, args, sys::SCTP_EOF)
}

/// `gen_sctp:abort(Socket, Assoc) -> ok | {error, posix()}`
///
/// OTP: `lib/kernel/src/gen_sctp.erl:abort/2` -> a zero-length `sendmsg` whose
/// `#sctp_sndrcvinfo.flags` is `[abort]`.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "abort", arity = 2, cost = 15)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_abort_2(socket_term: Term, assoc: Term) -> Result<NativeOutcome, Exception> {
    eof_or_abort(socket_term, assoc, sys::SCTP_ABORT)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "abort", arity = 2, cost = 15)]
pub fn bif_sctp_abort_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_sctp_eof_or_abort(call, args, sys::SCTP_ABORT)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn eof_or_abort(socket_term: Term, assoc: Term, flag: u16) -> Result<NativeOutcome, Exception> {
    // Both wrappers guard `#sctp_assoc_change{}` (`is_port(S)` plus the record
    // pattern); anything else is a `badarg`.
    let Some(assoc_id) = assoc_id_of(&assoc) else {
        return Err(badarg());
    };
    let info = sys::SndRcvInfo {
        flags: flag,
        assoc_id,
        ..Default::default()
    };
    send_impl(socket_term, info, Vec::new())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_impl(
    socket_term: Term,
    info: sys::SndRcvInfo,
    data: Vec<u8>,
) -> Result<NativeOutcome, Exception> {
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(NativeOutcome::Return(error_atom("closed")));
    };
    let (socket, stats) = res
        .with_value(|us| {
            let inner = us.clone_inner();
            (Arc::clone(&inner.sock_handle), Arc::clone(&inner.stats))
        })
        .map_err(|_| badarg())?;

    trap_io(
        async move {
            let Some(descriptor) = as_sctp(&socket) else {
                return SctpTrapReply::Error(erly_symbols::Atom::known("einval"));
            };
            loop {
                let mut guard = match descriptor.io().writable().await {
                    Ok(guard) => guard,
                    Err(error) => return SctpTrapReply::Error(io_reason_atom(&error)),
                };
                let raw = sys::raw_fd(descriptor.socket());
                match guard.try_io(|_| sys::send_message(raw, &data, None, Some(&info))) {
                    Ok(Ok(sent)) => {
                        stats.record_send(sent);
                        return SctpTrapReply::Atom(atom_ok());
                    }
                    Ok(Err(error)) => return SctpTrapReply::Error(io_reason_atom(&error)),
                    Err(_would_block) => continue,
                }
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        sctp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_sctp_trap_reply,
    )
}

// ---------------------------------------------------------------------------
// gen_sctp:peeloff/2
// ---------------------------------------------------------------------------

/// `gen_sctp:peeloff(Socket, Assoc) -> {ok, NewSocket} | {error, Reason}`
///
/// Branches one association off a one-to-many socket into a new one-to-one
/// socket. Linux exposes this as a `getsockopt(2)` that returns the new
/// descriptor, so no `libsctp` linkage is needed.
///
/// OTP: `lib/kernel/src/gen_sctp.erl:peeloff/2` -> `inet_sctp:peeloff/2`, which
/// copies `active`, `sctp_nodelay`, `priority`, `linger`, `reuseaddr`, `tos`,
/// `ttl`, `recvtos`, and `recvttl` onto the new socket.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "peeloff", arity = 2, cost = 30)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_peeloff_2(socket_term: Term, assoc: Term) -> Result<Term, Exception> {
    let Some(assoc_id) = assoc_id_of(&assoc) else {
        return Err(badarg());
    };
    let ReprView::Resource(rref) = socket_term.view() else {
        return Err(badarg());
    };
    let Some(res) = lookup_sctp(rref) else {
        return Ok(error_atom("closed"));
    };
    let (socket, binary_mode, soft_opts) = res
        .with_value(|us| {
            (
                us.clone_inner().sock_handle,
                us.binary_mode(),
                us.soft_opts(),
            )
        })
        .map_err(|_| badarg())?;
    let Some(descriptor) = as_sctp(&socket) else {
        return Ok(error_atom("einval"));
    };

    let peeled = match sys::peeloff(descriptor.socket(), assoc_id) {
        Ok(fd) => socket2::Socket::from(fd),
        Err(error) => return Ok(error_tuple(io_reason(&error))),
    };
    // The peeled descriptor inherits the parent's socket options from the
    // kernel; DREAM copies the driver-side ones OTP's `peeloff_opts/2` names.
    if let Err(error) = peeled.set_nonblocking(true) {
        return Ok(error_tuple(io_reason(&error)));
    }
    let new_descriptor = match tokio::io::unix::AsyncFd::new(peeled) {
        Ok(io) => SctpDescriptor::new(io),
        Err(error) => return Ok(error_tuple(io_reason(&error))),
    };
    let state = UdpSocketState::with_mode(
        DatagramSocket::Sctp(new_descriptor),
        async_bif::owning_pid_attribution(),
        binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.update_soft_opts(|soft| *soft = soft_opts.clone());
    let state = Resource::new_unregistered(state);
    let (_key, new_ref) = register_udp(state);
    Ok(ok_tuple(Term::resource(new_ref)))
}

// ---------------------------------------------------------------------------
// gen_sctp:controlling_process/2
// ---------------------------------------------------------------------------

/// `gen_sctp:controlling_process(Socket, Pid) -> ok | {error, Reason}`
///
/// In the default composition, shares the `gen_udp` transfer, which retargets
/// active-mode delivery and re-homes the owner used by the process-exit sweep.
///
/// OTP: `lib/kernel/src/gen_sctp.erl:controlling_process/2` ->
/// `inet:udp_controlling_process/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "controlling_process", arity = 2, cost = 5)]
pub fn bif_sctp_controlling_process_2(
    socket_term: Term,
    pid_term: Term,
) -> Result<Term, Exception> {
    crate::udp::udp_controlling_process(socket_term, pid_term)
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
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_error_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one gen_sctp:error_string/1 terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sctp_error_install_failure(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        TermIntegerSignMagnitude::Nonnegative(0) => Some("ok"),
        TermIntegerSignMagnitude::Nonnegative(number) => usize::try_from(number)
            .ok()
            .and_then(|index| ERROR_STRINGS.get(index))
            .copied(),
        TermIntegerSignMagnitude::Negative(_)
        | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow => None,
        TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger => {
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

// ---------------------------------------------------------------------------
// gen_sctp:connectx_init/3,4,5 -- the documented boundary
// ---------------------------------------------------------------------------

/// `gen_sctp:connectx_init/3` -- not hosted; answers `{error, enotsup}`.
///
/// Establishing a multi-homed association needs `sctp_connectx(3)`, which is a
/// `libsctp` helper with no `socket(2)`-level equivalent. Approximating it with
/// a single-address `connect(2)` would silently create a different association
/// than the caller asked for, so this reports the gap instead.
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 3, cost = 5)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connectx_init_3(_s: Term, _a: Term, _o: Term) -> Result<Term, Exception> {
    Ok(error_atom("enotsup"))
}

/// `gen_sctp:connectx_init/4` -- not hosted; see [`bif_sctp_connectx_init_3`].
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 4, cost = 5)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connectx_init_4(_s: Term, _a: Term, _b: Term, _o: Term) -> Result<Term, Exception> {
    Ok(error_atom("enotsup"))
}

/// `gen_sctp:connectx_init/5` -- not hosted; see [`bif_sctp_connectx_init_3`].
#[dreamvm_bif_macro::bif(module = "gen_sctp", name = "connectx_init", arity = 5, cost = 5)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_sctp_connectx_init_5(
    _s: Term,
    _a: Term,
    _b: Term,
    _o: Term,
    _t: Term,
) -> Result<Term, Exception> {
    Ok(error_atom("enotsup"))
}
