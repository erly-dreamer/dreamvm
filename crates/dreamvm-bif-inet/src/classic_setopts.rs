//! Prepared raw SETOPTS for the original classic socket Home head.
use crate::tcp::{
    ConnectKernelOpt as K, ParsedActiveOpt, SelectedInetSetOpt as O, SetoptsEntry as A,
    SoftOptSet as S,
};
use dreamvm_resources::socket_delivery::{
    ActiveMode, PreparedSocketNotice, SocketDeliveryRegistry, SocketKind,
};
use dreamvm_term::{Pid, ResourceRef};
use std::sync::Arc;

#[doc(hidden)]
pub struct PreparedClassicSetopts {
    pub(crate) resource: ResourceRef,
    deliveries: Arc<SocketDeliveryRegistry>,
    // The canonical Home lends this exact allocation, not a provider lookup.
    original_source: crate::classic_port::ClassicResource,
    pub(crate) entries: Vec<(O, Option<PreparedSocketNotice>)>,
    pub(crate) datagram: bool,
    pub(crate) malformed: bool,
}
impl PreparedClassicSetopts {
    pub(crate) fn prepare(
        resource: ResourceRef,
        original_source: crate::classic_port::ClassicResource,
        deliveries: Arc<SocketDeliveryRegistry>,
        port: &dreamvm_term::Port,
        owner: Option<Pid>,
        datagram: bool,
        data: &[u8],
    ) -> Result<Self, ()> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(data.len() / 5).map_err(|_| ())?;
        let mut cursor = data;
        let mut malformed = false;
        while cursor.len() >= 5 {
            let id = cursor[0];
            let value = i32::from_be_bytes(cursor[1..5].try_into().expect("checked option word"));
            cursor = &cursor[5..];
            let option = match parse(id, value, &mut cursor)? {
                Some(option) => option,
                None => {
                    malformed = true;
                    break;
                }
            };
            let notice = if matches!(&option, O::Action(A::Active(ParsedActiveOpt::Delta(_)))) {
                match &owner {
                    Some(owner) => Some(
                        deliveries
                            .prepare_passive_notice(
                                owner.clone(),
                                port.clone(),
                                if datagram {
                                    SocketKind::Udp
                                } else {
                                    SocketKind::Tcp
                                },
                            )
                            .map_err(|_| ())?,
                    ),
                    None => None,
                }
            } else {
                None
            };
            entries.push((option, notice));
        }
        // inet_set_opts accepts the incomplete ordinary suffix (len < 5).
        Ok(Self {
            resource,
            deliveries,
            original_source,
            entries,
            datagram,
            malformed,
        })
    }
    fn execute(&mut self) -> Result<Option<crate::ClassicTcpSetoptsInput>, erly_symbols::Atom> {
        let callback = match &self.original_source {
            crate::classic_port::ClassicResource::Connected(socket) => socket
                .with_value(|state| Arc::clone(&state.inner().option_callback))
                .ok(),
            _ => None,
        };
        let _callback = callback.as_ref().map(|callback| {
            callback
                .lock()
                .expect("socket option callback mutex poisoned")
        });
        let active_before = if self.datagram {
            None
        } else {
            crate::tcp::begin_original_tcp_active_callback(
                &self.original_source,
                &self.deliveries,
                self.entries
                    .iter()
                    .any(|(option, _)| matches!(option, O::Action(A::Active(_)))),
            )?
        };
        for (option, notice) in &mut self.entries {
            match option {
                O::Action(A::Soft(S::HighMsgqWatermark(limit) | S::LowMsgqWatermark(limit)))
                    if *limit == 0 || *limit == usize::MAX =>
                {
                    return Err(crate::atoms::atom_einval());
                }
                // inet_set_opts ignores these stream-only local fields on UDP.
                O::Action(A::SendTimeout(_) | A::SendTimeoutClose(_))
                | O::Action(A::Soft(
                    S::HighWatermark(_)
                    | S::LowWatermark(_)
                    | S::DelaySend(_)
                    | S::ShowEconnreset(_)
                    | S::ReadAhead(_),
                )) if self.datagram => {}
                O::Action(A::Soft(S::ReadPackets(count))) => {
                    // The driver validates read_packets only for datagrams.
                    if self.datagram {
                        if *count as i32 <= 0 {
                            return Err(crate::atoms::atom_einval());
                        }
                        crate::udp::apply_original_udp_setopt_with_passive(
                            match &self.original_source {
                                crate::classic_port::ClassicResource::Datagram(source) => source,
                                _ => unreachable!("canonical UDP Home allocation"),
                            },
                            &self.resource,
                            &self.deliveries,
                            option,
                            None,
                        )?;
                    }
                }
                O::Action(A::Active(update)) => {
                    if self.datagram {
                        crate::udp::apply_original_udp_setopt_with_passive(
                            match &self.original_source {
                                crate::classic_port::ClassicResource::Datagram(source) => source,
                                _ => unreachable!("canonical UDP Home allocation"),
                            },
                            &self.resource,
                            &self.deliveries,
                            option,
                            Some(notice),
                        )?;
                    } else {
                        crate::tcp::original_tcp_setopt_active_with_passive(
                            &self.original_source,
                            &self.resource,
                            &self.deliveries,
                            *update,
                            Some(notice),
                        )?;
                    }
                }
                O::Udp(multicast) if !self.datagram => {
                    apply_stream_multicast(&self.original_source, multicast)?
                }
                option if self.datagram => crate::udp::apply_original_udp_setopt_with_passive(
                    match &self.original_source {
                        crate::classic_port::ClassicResource::Datagram(source) => source,
                        _ => unreachable!("canonical UDP Home allocation"),
                    },
                    &self.resource,
                    &self.deliveries,
                    option,
                    None,
                )?,
                option => crate::tcp::original_tcp_setopt_apply(
                    &self.original_source,
                    &self.resource,
                    &self.deliveries,
                    option,
                )?,
            }
        }
        if self.malformed {
            return Err(crate::atoms::atom_einval());
        }
        crate::tcp::finish_original_tcp_active_callback(
            &self.original_source,
            &self.resource,
            &self.deliveries,
            active_before.as_ref(),
        )
    }
}
fn take_word(cursor: &mut &[u8]) -> Option<u32> {
    if cursor.len() < 4 {
        return None;
    }
    let value = u32::from_be_bytes(cursor[..4].try_into().expect("checked option word"));
    *cursor = &cursor[4..];
    Some(value)
}
pub(crate) fn parse(id: u8, value: i32, cursor: &mut &[u8]) -> Result<Option<O>, ()> {
    let boolean = value != 0;
    let unsigned = value as u32;
    let soft = |set| O::Action(A::Soft(set));
    let kernel = |set| O::Kernel(set, None);
    Ok(Some(match id {
        0 => kernel(K::ReuseAddr(boolean)),
        1 => kernel(K::KeepAlive(boolean)),
        2 => kernel(K::DontRoute(boolean)),
        3 => {
            let Some(seconds) = take_word(cursor) else {
                return Ok(None);
            };
            kernel(K::Linger(boolean, seconds))
        }
        4 => kernel(K::Broadcast(boolean)),
        5 => {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(4).map_err(|_| ())?;
            bytes.extend_from_slice(&value.to_ne_bytes());
            kernel(K::Raw {
                level: libc::SOL_SOCKET,
                optname: libc::SO_OOBINLINE,
                value: bytes,
            })
        }
        6 => kernel(K::SendBuffer(unsigned as usize)),
        7 => O::Kernel(
            K::RecvBuffer(unsigned as usize),
            Some(S::RecbufHint(value.max(0) as u32)),
        ),
        8 => O::Kernel(K::Priority(value), Some(S::Priority(value))),
        9 => kernel(K::Tos(unsigned)),
        10 => kernel(K::NoDelay(boolean)),
        11 => O::Udp(crate::udp::SelectedUdpSetOpt::MulticastIf(unsigned)),
        12 => O::Udp(crate::udp::SelectedUdpSetOpt::MulticastTtl(unsigned)),
        13 => O::Udp(crate::udp::SelectedUdpSetOpt::MulticastLoop(boolean)),
        14 | 15 => {
            let Some(index) = take_word(cursor) else {
                return Ok(None);
            };
            let membership = match value {
                1 => {
                    let Some(group) = take_word(cursor) else {
                        return Ok(None);
                    };
                    let Some(interface) = take_word(cursor) else {
                        return Ok(None);
                    };
                    crate::udp::SelectedUdpMembership::V4 {
                        group: std::net::Ipv4Addr::from(group.to_be_bytes()),
                        interface: std::net::Ipv4Addr::from(interface.to_be_bytes()),
                        index,
                    }
                }
                2 => {
                    if cursor.len() < 16 {
                        return Ok(None);
                    }
                    let group = std::net::Ipv6Addr::from(
                        <[u8; 16]>::try_from(&cursor[..16]).expect("checked IPv6 membership"),
                    );
                    *cursor = &cursor[16..];
                    crate::udp::SelectedUdpMembership::V6 { group, index }
                }
                _ => return Ok(None),
            };
            O::Udp(crate::udp::SelectedUdpSetOpt::Membership {
                join: id == 14,
                membership,
            })
        }
        16 => kernel(K::Ipv6Only(boolean)),
        17 | 18 => kernel(K::ReusePort(boolean)),
        19 => O::Action(A::Other),
        20 => soft(S::Buffer(value.max(1) as u32)),
        21 => soft(S::Header(unsigned)),
        22 => O::Action(A::Active(match value {
            0 => ParsedActiveOpt::Mode(ActiveMode::Passive),
            1 => ParsedActiveOpt::Mode(ActiveMode::True),
            2 => ParsedActiveOpt::Mode(ActiveMode::Once),
            3 => {
                if cursor.len() < 2 {
                    return Ok(None);
                }
                let count =
                    i16::from_be_bytes(cursor[..2].try_into().expect("checked active count"));
                *cursor = &cursor[2..];
                ParsedActiveOpt::Delta(count)
            }
            _ => ParsedActiveOpt::Mode(ActiveMode::DriverWord(value)),
        })),
        23 => soft(S::Packet(packet_mode(value))),
        24 => soft(S::DriverMode(value)),
        25 => soft(S::DriverDeliver(value)),
        26 => O::Action(A::ExitOnClose(value)),
        27 => soft(S::HighWatermark(value.max(0) as u32)),
        28 => soft(S::LowWatermark(value.max(0) as u32)),
        30 => O::Action(A::SendTimeout(if unsigned == u32::MAX {
            None
        } else {
            Some(u64::from(unsigned))
        })),
        31 => soft(S::DelaySend(boolean)),
        32 => soft(S::PacketSize(unsigned)),
        33 => soft(S::ReadPackets(unsigned)),
        34 => {
            let Some(name) = take_word(cursor) else {
                return Ok(None);
            };
            let Some(size) = take_word(cursor) else {
                return Ok(None);
            };
            let size = size as usize;
            if cursor.len() < size {
                return Ok(None);
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| ())?;
            bytes.extend_from_slice(&cursor[..size]);
            *cursor = &cursor[size..];
            kernel(K::Raw {
                level: value,
                optname: name as i32,
                value: bytes,
            })
        }
        35 => O::Action(A::SendTimeoutClose(value)),
        36 => soft(S::HighMsgqWatermark(value as usize)),
        37 => soft(S::LowMsgqWatermark(value as usize)),
        38 => {
            if value < 0 || cursor.len() < unsigned as usize {
                return Ok(None);
            }
            let size = unsigned as usize;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| ())?;
            bytes.extend_from_slice(&cursor[..size]);
            *cursor = &cursor[size..];
            soft(S::NetNamespace(Arc::from(bytes)))
        }
        39 => soft(S::ShowEconnreset(boolean)),
        40 => soft(S::LineDelimiter(unsigned as u8)),
        41 => kernel(K::Tclass(unsigned)),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        42 => {
            if value < 0 || cursor.len() < unsigned as usize || unsigned as usize > libc::IFNAMSIZ {
                return Ok(None);
            }
            let size = unsigned as usize;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(libc::IFNAMSIZ).map_err(|_| ())?;
            bytes.resize(libc::IFNAMSIZ, 0);
            bytes[..size].copy_from_slice(&cursor[..size]);
            *cursor = &cursor[size..];
            kernel(K::BindToDevice(bytes))
        }
        43 => kernel(K::RecvTos(boolean)),
        44 => kernel(K::RecvTclass(boolean)),
        46 => kernel(K::Ttl(unsigned)),
        47 => kernel(K::RecvTtl(boolean)),
        48 => O::Kernel(K::NoPush(boolean), Some(S::Nopush(boolean))),
        49 => soft(S::ReadAhead(boolean)),
        50 => O::Action(A::Other),
        51 => kernel(K::KeepCount(unsigned)),
        52 => kernel(K::KeepIdle(unsigned)),
        53 => kernel(K::KeepInterval(unsigned)),
        54 => O::Kernel(K::UserTimeout(unsigned), Some(S::UserTimeout(unsigned))),
        99 => soft(S::Debug(boolean)),
        _ => return Ok(None),
    }))
}

/// The callback source and original profile activity prepared before effects.
#[doc(hidden)]
pub struct PreparedClassicSetoptsControl {
    callback: PreparedClassicSetopts,
    reply: Vec<u8>,
    activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
}
impl PreparedClassicSetoptsControl {
    /// Transfer original callback custody and activity for independent offloan phases.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        PreparedClassicSetoptsCallback,
        Arc<dreamvm_resources::port_profile::PortActivityToken>,
    ) {
        (
            PreparedClassicSetoptsCallback {
                callback: self.callback,
                reply: self.reply,
            },
            self.activity,
        )
    }
}
/// One preadmitted raw callback, retaining all unused notice and resource sources.
#[doc(hidden)]
pub struct PreparedClassicSetoptsCallback {
    callback: PreparedClassicSetopts,
    reply: Vec<u8>,
}
impl PreparedClassicSetoptsCallback {
    /// Execute the original wire prefix once and transfer its admitted byte result.
    pub fn execute(mut self) -> (Vec<u8>, Option<crate::ClassicTcpSetoptsInput>) {
        let mut input = None;
        match self.callback.execute() {
            Ok(trigger) => {
                self.reply.push(1);
                input = trigger;
            }
            Err(error) => {
                self.reply.push(0);
                self.reply.extend_from_slice(error.as_str().as_bytes());
            }
        }
        (self.reply, input)
    }
}
impl crate::classic_port::ClassicPortResource {
    /// Admit raw SETOPTS callback, numeric-active notices and reply before mutation.
    /// Storage refusal preserves the original Home request and socket state.
    ///
    /// # Errors
    /// Returns storage refusal before any wire-prefix effect.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "internal admission refusal retains the original Home request"
    )]
    pub fn prepare_control_setopts(
        &self,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedClassicSetoptsControl>, ()> {
        if operation != 0x03f1_a307 {
            return Ok(None);
        }
        let datagram = self.driver_metadata().ok_or(())?.0 == "udp_inet";
        let callback = PreparedClassicSetopts::prepare(
            self.as_resource_ref(),
            match self.original_resource() {
                crate::classic_port::ClassicResource::Datagram(resource) => {
                    crate::classic_port::ClassicResource::Datagram(resource.clone())
                }
                crate::classic_port::ClassicResource::Connected(resource) => {
                    crate::classic_port::ClassicResource::Connected(resource.clone())
                }
                crate::classic_port::ClassicResource::Listener(resource) => {
                    crate::classic_port::ClassicResource::Listener(resource.clone())
                }
            },
            self.control_deliveries(),
            self.control_port(),
            self.owner(),
            datagram,
            data,
        )?;
        let mut reply = Vec::new();
        reply.try_reserve_exact(32).map_err(|_| ())?;
        let activity = self.activity_source().ok_or(())?.reserve()?;
        Ok(Some(PreparedClassicSetoptsControl {
            callback,
            reply,
            activity,
        }))
    }
}

fn apply_stream_multicast(
    original: &crate::classic_port::ClassicResource,
    option: &crate::udp::SelectedUdpSetOpt,
) -> Result<(), erly_symbols::Atom> {
    if let crate::classic_port::ClassicResource::Connected(socket) = original {
        let inner = socket
            .with_value(|state| state.clone_inner())
            .map_err(|_| crate::atoms::atom_einval())?;
        return inner
            .socket_fd
            .with_descriptor(|descriptor| apply_multicast_external(descriptor, option));
    }
    let crate::classic_port::ClassicResource::Listener(listener) = original else {
        return Err(crate::atoms::atom_einval());
    };
    let inner = listener
        .with_value(|state| state.clone_inner())
        .map_err(|_| crate::atoms::atom_einval())?;
    let fd = inner.kind().ok_or_else(crate::atoms::atom_einval)?;
    apply_multicast_fd(fd.owned_fd(), option)
}
pub(crate) fn apply_multicast_external(
    fd: crate::socket_descriptor::Nonowning,
    option: &crate::udp::SelectedUdpSetOpt,
) -> Result<(), erly_symbols::Atom> {
    use crate::udp::{SelectedUdpMembership as Membership, SelectedUdpSetOpt as Option};
    let write = |level, option, bytes: &[u8]| {
        let _ = crate::raw_sockopt::raw_setsockopt_ordinal(fd.0, level, option, bytes);
    };
    match option {
        Option::MulticastTtl(value) => {
            write(libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, &[*value as u8])
        }
        Option::MulticastLoop(value) => write(
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_LOOP,
            &[u8::from(*value)],
        ),
        Option::MulticastIf(encoded) => {
            let address = fd.address(false).map_err(|_| crate::atoms::atom_einval())?;
            if address.is_ipv4() {
                write(
                    libc::IPPROTO_IP,
                    libc::IP_MULTICAST_IF,
                    &encoded.to_be_bytes(),
                );
            } else if address.is_ipv6() {
                write(
                    libc::IPPROTO_IPV6,
                    libc::IPV6_MULTICAST_IF,
                    &encoded.to_be().to_ne_bytes(),
                );
            } else {
                return Err(crate::atoms::atom_einval());
            }
        }
        Option::Membership { join, membership } => {
            let address = fd.address(false).map_err(|_| crate::atoms::atom_einval())?;
            match membership {
                Membership::V4 {
                    group,
                    interface,
                    index,
                } if address.is_ipv4() => {
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    let mut bytes = [0; 12];
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    let mut bytes = [0; 8];
                    bytes[..4].copy_from_slice(&group.octets());
                    bytes[4..8].copy_from_slice(&interface.octets());
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    bytes[8..].copy_from_slice(&(*index as i32).to_ne_bytes());
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    if *index != 0 {
                        return Err(crate::atoms::atom_einval());
                    }
                    write(
                        libc::IPPROTO_IP,
                        if *join {
                            libc::IP_ADD_MEMBERSHIP
                        } else {
                            libc::IP_DROP_MEMBERSHIP
                        },
                        &bytes,
                    );
                }
                Membership::V6 { group, index } if address.is_ipv6() => {
                    let mut bytes = [0; 20];
                    bytes[..16].copy_from_slice(&group.octets());
                    bytes[16..].copy_from_slice(&index.to_ne_bytes());
                    write(
                        libc::IPPROTO_IPV6,
                        if *join {
                            libc::IPV6_ADD_MEMBERSHIP
                        } else {
                            libc::IPV6_DROP_MEMBERSHIP
                        },
                        &bytes,
                    );
                }
                _ => return Err(crate::atoms::atom_einval()),
            }
        }
    }
    Ok(())
}

fn apply_multicast_fd(
    fd: impl std::os::fd::AsFd,
    option: &crate::udp::SelectedUdpSetOpt,
) -> Result<(), erly_symbols::Atom> {
    use crate::udp::{SelectedUdpMembership as Membership, SelectedUdpSetOpt as Option};
    let einval = erly_symbols::Atom::known("einval");
    let socket = socket2::SockRef::from(&fd);
    match option {
        // These two IP-level writes do not propagate host/family errors.
        Option::MulticastTtl(ttl) => {
            let _ = socket.set_multicast_ttl_v4(*ttl);
        }
        Option::MulticastLoop(on) => {
            let _ = socket.set_multicast_loop_v4(*on);
        }
        Option::MulticastIf(encoded) => {
            let address = socket.local_addr().map_err(|_| einval.clone())?;
            if address.is_ipv4() {
                let _ =
                    socket.set_multicast_if_v4(&std::net::Ipv4Addr::from(encoded.to_be_bytes()));
            } else if address.is_ipv6() {
                let _ = socket.set_multicast_if_v6(encoded.to_be());
            } else {
                return Err(einval);
            }
        }
        Option::Membership { join, membership } => {
            let address = socket.local_addr().map_err(|_| einval.clone())?;
            match membership {
                Membership::V4 {
                    group,
                    interface,
                    index,
                } if address.is_ipv4() => {
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    {
                        let mut request = [0_u8; 12];
                        request[..4].copy_from_slice(&group.octets());
                        request[4..8].copy_from_slice(&interface.octets());
                        request[8..].copy_from_slice(&(*index as i32).to_ne_bytes());
                        let name = if *join {
                            libc::IP_ADD_MEMBERSHIP
                        } else {
                            libc::IP_DROP_MEMBERSHIP
                        };
                        let _ = crate::raw_sockopt::raw_setsockopt(
                            &fd,
                            libc::IPPROTO_IP,
                            name,
                            &request,
                        );
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    {
                        // Non-Linux prim_inet omits the index word on the wire.
                        if *index != 0 {
                            return Err(einval);
                        }
                        let _ = if *join {
                            socket.join_multicast_v4(group, interface)
                        } else {
                            socket.leave_multicast_v4(group, interface)
                        };
                    }
                }
                Membership::V6 { group, index } if address.is_ipv6() => {
                    let _ = if *join {
                        socket.join_multicast_v6(group, *index)
                    } else {
                        socket.leave_multicast_v6(group, *index)
                    };
                }
                _ => return Err(einval),
            }
        }
    }
    Ok(())
}

pub(crate) fn packet_mode(value: i32) -> crate::resource::PacketMode {
    match value {
        0..=2 => crate::resource::PacketMode::Size(value as u8),
        3 => crate::resource::PacketMode::Size(4),
        4 => crate::resource::PacketMode::Named("asn1".into()),
        5 => crate::resource::PacketMode::Named("sunrm".into()),
        6 => crate::resource::PacketMode::Named("cdr".into()),
        7 => crate::resource::PacketMode::Named("fcgi".into()),
        8 => crate::resource::PacketMode::Named("line".into()),
        9 => crate::resource::PacketMode::Named("tpkt".into()),
        10 => crate::resource::PacketMode::Named("http".into()),
        11 => crate::resource::PacketMode::Named("httph".into()),
        12 => crate::resource::PacketMode::Named("ssl_tls".into()),
        13 => crate::resource::PacketMode::Named("http_bin".into()),
        14 => crate::resource::PacketMode::Named("httph_bin".into()),
        _ => crate::resource::PacketMode::DriverWord(value),
    }
}

#[cfg(test)]
mod active_callback_tests {
    use super::*;
    use crate::resource::{AcceptedStream, SocketState, TcpRole};
    use crate::socket_descriptor::ClassicSocket;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::task::Poll;
    use std::time::Duration;

    #[tokio::test]
    async fn selection_uses_the_complete_successful_option_callback() {
        for rejected in [true, false] {
            let domain = dreamvm_term::VmIdentityDomain::new();
            let owner = domain.mint_pid(1, 0).unwrap();
            let port = domain.mint_port(1).unwrap();
            let deliveries = Arc::new(SocketDeliveryRegistry::new(domain));
            let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let donor = std::net::TcpStream::connect(destination.local_addr().unwrap()).unwrap();
            let (mut peer, _) = destination.accept().unwrap();
            let descriptor = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
            let state = SocketState::new_with_role(
                AcceptedStream::External(descriptor.clone()),
                Some(owner.clone()),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
                TcpRole::Listening,
            )
            .unwrap()
            // A classic port carries its canonical activity source; active input
            // publishes through the delivery route registered for that port.
            .with_classic_activity(
                dreamvm_resources::port_profile::PortActivitySource::new(
                    port.clone(),
                    dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                        tokio::sync::Notify::new(),
                    )),
                ),
            );
            if !rejected {
                state.set_unregistered_active(ActiveMode::True);
            }
            let inner = state.clone_inner();
            let socket = dreamvm_resources::Resource::new_unregistered(state);
            let resource = socket.as_resource_ref();
            let mut input =
                crate::ClassicTcpInput::prepare(socket.clone(), tokio::runtime::Handle::current())
                    .unwrap();
            input.admit_accept().unwrap();
            assert!(
                std::future::poll_fn(|cx| Poll::Ready(input.poll_input(cx, None).is_pending()))
                    .await
            );
            {
                let mut role = inner.role.lock().unwrap();
                descriptor.replace(donor.as_raw_fd(), (1, 1)).unwrap();
                *role = TcpRole::Connected;
            }
            // A rejected suffix retains fields without executing the final
            // selection. An intermediate false followed by the original true
            // likewise cannot create an event for the replacement descriptor.
            let data: &[u8] = if rejected {
                &[22, 0, 0, 0, 1, 255, 0, 0, 0, 0]
            } else {
                &[22, 0, 0, 0, 0, 22, 0, 0, 0, 1]
            };
            let mut callback = PreparedClassicSetopts::prepare(
                resource,
                crate::classic_port::ClassicResource::Connected(socket.clone()),
                deliveries.clone(),
                &port,
                Some(owner),
                false,
                data,
            )
            .unwrap();
            assert_eq!(callback.execute().is_err(), rejected);
            assert!(
                socket
                    .with_value(
                        |state| state.active_mode_with(|id| deliveries.active_mode(id))
                            == ActiveMode::True
                    )
                    .unwrap()
            );
            peer.write_all(b"retained").unwrap();
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(100),
                    std::future::poll_fn(|cx| input.poll_input(cx, None))
                )
                .await
                .is_err(),
                "only the successful whole-callback delta can select current input"
            );
            let _ready = std::net::TcpStream::connect(old.local_addr().unwrap()).unwrap();
            let event = tokio::time::timeout(
                Duration::from_secs(2),
                std::future::poll_fn(|cx| input.poll_input(cx, None)),
            )
            .await
            .unwrap();
            // The socket is active, with a route even when a later option rejected
            // the callback, so the same poll frames and publishes what it read from
            // the current (donor) descriptor instead of dropping it.
            assert!(
                matches!(event, crate::ClassicTcpInputEvent::Active { alive: true }),
                "the original selected event must still read the current descriptor"
            );
            donor.set_nonblocking(true).unwrap();
            let unread = std::io::Read::read(&mut &donor, &mut [0u8; 8]);
            assert!(
                matches!(&unread, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
                "the current descriptor's bytes were consumed: {unread:?}"
            );
            crate::resource::socket_close(&inner);
        }
    }
}
