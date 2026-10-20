//! The `sctp_*` option family for `inet:setopts/2` and `inet:getopts/2`.
//!
//! Each option is an Erlang record (a tuple whose head is the record name)
//! mirroring an `IPPROTO_SCTP` structure. `inet_sctp.hrl` defines the record
//! shapes; `prim_inet:type_opt_1/1` defines the per-field defaults an
//! `undefined` field takes on the way to the kernel.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use crate::sctp_sys as sys;

/// Address specification for address-bearing SCTP options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SctpAddrSpec {
    Any(u16),
    Ip(IpAddr, u16),
}

/// Convert an [`SctpAddrSpec`] into a 128-byte `sockaddr_storage` image.
pub(crate) fn sctp_addr_spec_to_storage(spec: Option<&SctpAddrSpec>, _is_ipv6: bool) -> [u8; 128] {
    match spec {
        None | Some(SctpAddrSpec::Any(_)) => [0u8; 128],
        Some(SctpAddrSpec::Ip(ip, port)) => match ip {
            IpAddr::V4(v4) if v4.is_unspecified() && *port == 0 => [0u8; 128],
            IpAddr::V6(v6) if v6.is_unspecified() && *port == 0 => [0u8; 128],
            IpAddr::V4(v4) => {
                let (bytes, _) =
                    sys::sockaddr_to_bytes(&SocketAddr::V4(SocketAddrV4::new(*v4, *port)));
                bytes
            }
            IpAddr::V6(v6) => {
                let (bytes, _) =
                    sys::sockaddr_to_bytes(&SocketAddr::V6(SocketAddrV6::new(*v6, *port, 0, 0)));
                bytes
            }
        },
    }
}

/// Convert an [`SctpAddrSpec`] into a `sockaddr_storage` image for `sctp_paddrinfo` requests.
pub(crate) fn sctp_paddrinfo_req_address(spec: Option<&SctpAddrSpec>, is_ipv6: bool) -> [u8; 128] {
    match spec {
        None | Some(SctpAddrSpec::Any(_)) => {
            let mut out = [0u8; 128];
            let family = if is_ipv6 {
                libc::AF_INET6
            } else {
                libc::AF_INET
            };
            out[0..2].copy_from_slice(&(family as u16).to_ne_bytes());
            out
        }
        Some(SctpAddrSpec::Ip(ip, port)) => {
            let socket_addr = match ip {
                IpAddr::V4(v4) => SocketAddr::V4(SocketAddrV4::new(*v4, *port)),
                IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(*v6, *port, 0, 0)),
            };
            let (bytes, _) = sys::sockaddr_to_bytes(&socket_addr);
            bytes
        }
    }
}

/// Decode a 128-byte `sockaddr_storage` image into a `{IP, Port}` term value.
pub(crate) fn decode_sctp_addr(bytes: &[u8; 128], is_ipv6: bool) -> crate::inet_getopts::Value {
    use crate::inet_getopts::Value;
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]) as i32;
    if family == libc::AF_INET {
        let port = u16::from_be_bytes([bytes[2], bytes[3]]);
        let ip = Value::tuple(vec![
            Value::from(bytes[4] as i64),
            Value::from(bytes[5] as i64),
            Value::from(bytes[6] as i64),
            Value::from(bytes[7] as i64),
        ]);
        Value::tuple(vec![ip, Value::from(port as i64)])
    } else if family == libc::AF_INET6 {
        let port = u16::from_be_bytes([bytes[2], bytes[3]]);
        let mut segments = Vec::with_capacity(8);
        for i in 0..8 {
            let seg = u16::from_be_bytes([bytes[8 + i * 2], bytes[8 + i * 2 + 1]]);
            segments.push(Value::from(seg as i64));
        }
        Value::tuple(vec![Value::tuple(segments), Value::from(port as i64)])
    } else if is_ipv6 {
        let segments: Vec<Value> = (0..8).map(|_| Value::from(0)).collect();
        Value::tuple(vec![Value::tuple(segments), Value::from(0)])
    } else {
        let octets: Vec<Value> = (0..4).map(|_| Value::from(0)).collect();
        Value::tuple(vec![Value::tuple(octets), Value::from(0)])
    }
}

/// Decode an [`sys::SctpPaddrInfo`] into `#sctp_paddrinfo{}` term value.
pub(crate) fn decode_sctp_paddrinfo(
    info: &sys::SctpPaddrInfo,
    is_ipv6: bool,
) -> crate::inet_getopts::Value {
    use crate::inet_getopts::Value;
    let named = |name: &str| {
        Value::Atom(
            erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static SCTP record atom"),
        )
    };
    let state_atom = match info.state {
        0 => named("inactive"),
        2 => named("active"),
        3 => named("unconfirmed"),
        _ => named("undefined"),
    };
    Value::tuple(vec![
        named("sctp_paddrinfo"),
        Value::from(i64::from(info.assoc_id as u32)),
        decode_sctp_addr(&info.address, is_ipv6),
        state_atom,
        Value::from(info.cwnd as i64),
        Value::from(info.srtt as i64),
        Value::from(info.rto as i64),
        Value::from(info.mtu as i64),
    ])
}

/// Source-free SCTP socket option prepared under one lexical process borrow.
/// The kernel write receives no process term or owner coordinate.
pub(crate) enum SelectedOpenOption {
    Int(i32, i32),
    InitMsg(sys::InitMsg),
    Events(sys::EventSubscribe),
    RtoInfo(sys::RtoInfo),
    AssocParams(sys::AssocParams),
    Adaptation(sys::SetAdaptation),
    DefaultSend(sys::SndRcvInfo),
    DelayedAck(sys::AssocValue),
    PrimaryAddr(sys::SctpPrim),
    SetPeerPrimaryAddr(sys::SctpSetPeerPrim),
    PeerAddrParams(sys::SctpPaddrParams),
}

fn selected_projection<T>(
    value: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    value.map_err(|error| match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            dreamvm_bif_traits::ExceptionSpec::SystemLimit
        }
        _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
    })
}

fn selected_record_field<T>(
    record: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(
        dreamvm_bif_traits::TermRef<'field>,
    ) -> Result<T, dreamvm_bif_traits::ExceptionSpec>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    selected_projection(record.with_tuple_element(index, read))?
        .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?
}

fn selected_record(
    value: dreamvm_bif_traits::TermRef<'_>,
    tag: &str,
    arity: usize,
) -> Result<(), dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    if selected_projection(value.tuple_arity())? != Some(arity) {
        return Err(ExceptionSpec::Badarg);
    }
    let name = selected_record_field(value, 0, |field| selected_projection(field.as_atom()))?;
    if name.as_ref().is_some_and(|name| name.as_str() == tag) {
        Ok(())
    } else {
        Err(ExceptionSpec::Badarg)
    }
}

fn selected_integer(
    value: dreamvm_bif_traits::TermRef<'_>,
    undefined: bool,
) -> Result<i64, dreamvm_bif_traits::ExceptionSpec> {
    if let Some(number) = value.as_small() {
        return Ok(number);
    }
    if undefined
        && selected_projection(value.as_atom())?
            .as_ref()
            .is_some_and(|name| name.as_str() == "undefined")
    {
        return Ok(0);
    }
    Err(dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_unsigned(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u64, dreamvm_bif_traits::ExceptionSpec> {
    u64::try_from(selected_integer(value, true)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_bool(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<bool, dreamvm_bif_traits::ExceptionSpec> {
    match selected_projection(value.as_atom())?
        .as_ref()
        .map(|name| name.as_str())
    {
        Some("true") => Ok(true),
        Some("false" | "undefined") => Ok(false),
        _ => Err(dreamvm_bif_traits::ExceptionSpec::Badarg),
    }
}

fn selected_u16_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u16, dreamvm_bif_traits::ExceptionSpec> {
    u16::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_u32_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u32, dreamvm_bif_traits::ExceptionSpec> {
    u32::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_assoc_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
    allow_undefined: bool,
) -> Result<i32, dreamvm_bif_traits::ExceptionSpec> {
    i32::try_from(selected_record_field(value, index, |field| {
        selected_integer(field, allow_undefined)
    })?)
    .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_bool_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u8, dreamvm_bif_traits::ExceptionSpec> {
    Ok(u8::from(selected_record_field(
        value,
        index,
        selected_bool,
    )?))
}

fn selected_ip_tuple(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<IpAddr, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    match selected_projection(value.tuple_arity())? {
        Some(4) => {
            let a = selected_record_field(value, 0, |child| {
                let u = selected_integer(child, false)?;
                u8::try_from(u).map_err(|_| ExceptionSpec::Badarg)
            })?;
            let b = selected_record_field(value, 1, |child| {
                let u = selected_integer(child, false)?;
                u8::try_from(u).map_err(|_| ExceptionSpec::Badarg)
            })?;
            let c = selected_record_field(value, 2, |child| {
                let u = selected_integer(child, false)?;
                u8::try_from(u).map_err(|_| ExceptionSpec::Badarg)
            })?;
            let d = selected_record_field(value, 3, |child| {
                let u = selected_integer(child, false)?;
                u8::try_from(u).map_err(|_| ExceptionSpec::Badarg)
            })?;
            Ok(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
        }
        Some(8) => {
            let mut octets = [0u16; 8];
            for (i, octet) in octets.iter_mut().enumerate() {
                *octet = selected_record_field(value, i, |child| {
                    let u = selected_integer(child, false)?;
                    u16::try_from(u).map_err(|_| ExceptionSpec::Badarg)
                })?;
            }
            Ok(IpAddr::V6(Ipv6Addr::new(
                octets[0], octets[1], octets[2], octets[3], octets[4], octets[5], octets[6],
                octets[7],
            )))
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn parse_sctp_addr_term(
    term: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SctpAddrSpec>, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    if let Some(atom) = selected_projection(term.as_atom())? {
        return match atom.as_str() {
            "undefined" => Ok(None),
            "any" => Ok(Some(SctpAddrSpec::Any(0))),
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    if let Some(2) = selected_projection(term.tuple_arity())? {
        if let Ok(Some(fam)) =
            selected_record_field(term, 0, |first| selected_projection(first.as_atom()))
        {
            if fam.as_str() == "any" {
                let port = selected_record_field(term, 1, |second| {
                    let u = selected_unsigned(second)?;
                    u16::try_from(u).map_err(|_| ExceptionSpec::Badarg)
                })?;
                return Ok(Some(SctpAddrSpec::Any(port)));
            } else if fam.as_str() == "inet" || fam.as_str() == "inet6" {
                return selected_record_field(term, 1, parse_sctp_addr_term);
            }
        }
        let ip = selected_record_field(term, 0, selected_ip_tuple)?;
        let port = selected_record_field(term, 1, |second| {
            let u = selected_unsigned(second)?;
            u16::try_from(u).map_err(|_| ExceptionSpec::Badarg)
        })?;
        return Ok(Some(SctpAddrSpec::Ip(ip, port)));
    }
    if let Ok(dreamvm_term::LexicalTermClass::Map { .. }) = selected_projection(term.class()) {
        let mut port = 0u16;
        let mut ip = None;
        let _ = selected_projection(term.visit_map_entries(|k, v| {
            if let Ok(Some(atom)) = selected_projection(k.as_atom()) {
                if atom.as_str() == "port" {
                    if let Ok(p) = selected_unsigned(v)
                        && let Ok(p) = u16::try_from(p)
                    {
                        port = p;
                    }
                } else if (atom.as_str() == "addr" || atom.as_str() == "ip")
                    && let Ok(parsed_ip) = selected_ip_tuple(v)
                {
                    ip = Some(parsed_ip);
                }
            }
            true
        }))?;
        if let Some(ip) = ip {
            return Ok(Some(SctpAddrSpec::Ip(ip, port)));
        }
    }
    Err(ExceptionSpec::Badarg)
}

fn selected_addr_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<Option<SctpAddrSpec>, dreamvm_bif_traits::ExceptionSpec> {
    selected_record_field(value, index, parse_sctp_addr_term)
}

fn selected_paddrparams_flags(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u32, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    selected_record_field(value, index, |list| {
        if let Some(atom) = selected_projection(list.as_atom())?
            && atom.as_str() == "undefined"
        {
            return Ok(0);
        }
        let mut flags = 0u32;
        let mut failure = None;
        let visit = selected_projection(list.visit_list(64, |item| {
            let elem = match item {
                dreamvm_bif_traits::TermRefListItem::Element(e) => e,
                dreamvm_bif_traits::TermRefListItem::ImproperTail(_) => {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                }
            };
            let atom = match selected_projection(elem.as_atom()) {
                Ok(Some(a)) => a,
                _ => {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                }
            };
            let bit = match atom.as_str() {
                "hb_enable" => sys::SPP_HB_ENABLE,
                "hb_disable" => sys::SPP_HB_DISABLE,
                "hb_demand" => sys::SPP_HB_DEMAND,
                "pmtud_enable" => sys::SPP_PMTUD_ENABLE,
                "pmtud_disable" => sys::SPP_PMTUD_DISABLE,
                "sackdelay_enable" => sys::SPP_SACKDELAY_ENABLE,
                "sackdelay_disable" => sys::SPP_SACKDELAY_DISABLE,
                _ => {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                }
            };
            flags |= bit;
            true
        }))?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        if !matches!(visit, dreamvm_term::RegionSetListVisit::Proper { .. }) {
            return Err(ExceptionSpec::Badarg);
        }
        if flags & sys::SPP_HB_ENABLE != 0 && flags & sys::SPP_HB_DISABLE != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        if flags & sys::SPP_PMTUD_ENABLE != 0 && flags & sys::SPP_PMTUD_DISABLE != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        if flags & sys::SPP_SACKDELAY_ENABLE != 0 && flags & sys::SPP_SACKDELAY_DISABLE != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        Ok(flags)
    })
}

pub(crate) fn selected_open_option(
    name: &str,
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<SelectedOpenOption, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    let option = match name {
        "sctp_nodelay" | "sctp_disable_fragments" | "sctp_i_want_mapped_v4_addr" => {
            let code = match name {
                "sctp_nodelay" => sys::SCTP_NODELAY,
                "sctp_disable_fragments" => sys::SCTP_DISABLE_FRAGMENTS,
                _ => sys::SCTP_I_WANT_MAPPED_V4_ADDR,
            };
            SelectedOpenOption::Int(code, i32::from(selected_bool(value)?))
        }
        "sctp_autoclose" | "sctp_maxseg" => {
            let code = if name == "sctp_autoclose" {
                sys::SCTP_AUTOCLOSE
            } else {
                sys::SCTP_MAXSEG
            };
            SelectedOpenOption::Int(
                code,
                i32::try_from(selected_unsigned(value)?).map_err(|_| ExceptionSpec::Badarg)?,
            )
        }
        "sctp_initmsg" => {
            selected_record(value, "sctp_initmsg", 5)?;
            SelectedOpenOption::InitMsg(sys::InitMsg {
                num_ostreams: selected_u16_field(value, 1)?,
                max_instreams: selected_u16_field(value, 2)?,
                max_attempts: selected_u16_field(value, 3)?,
                max_init_timeo: selected_u16_field(value, 4)?,
            })
        }
        "sctp_events" => {
            selected_record(value, "sctp_event_subscribe", 10)?;
            SelectedOpenOption::Events(sys::EventSubscribe {
                data_io: selected_bool_field(value, 1)?,
                association: selected_bool_field(value, 2)?,
                address: selected_bool_field(value, 3)?,
                send_failure: selected_bool_field(value, 4)?,
                peer_error: selected_bool_field(value, 5)?,
                shutdown: selected_bool_field(value, 6)?,
                partial_delivery: selected_bool_field(value, 7)?,
                adaptation_layer: selected_bool_field(value, 8)?,
            })
        }
        "sctp_rtoinfo" => {
            selected_record(value, "sctp_rtoinfo", 5)?;
            SelectedOpenOption::RtoInfo(sys::RtoInfo {
                assoc_id: selected_assoc_field(value, 1, true)?,
                initial: selected_u32_field(value, 2)?,
                max: selected_u32_field(value, 3)?,
                min: selected_u32_field(value, 4)?,
            })
        }
        "sctp_associnfo" => {
            selected_record(value, "sctp_assocparams", 7)?;
            SelectedOpenOption::AssocParams(sys::AssocParams {
                assoc_id: selected_assoc_field(value, 1, true)?,
                asocmaxrxt: selected_u16_field(value, 2)?,
                number_peer_destinations: selected_u16_field(value, 3)?,
                peer_rwnd: selected_u32_field(value, 4)?,
                local_rwnd: selected_u32_field(value, 5)?,
                cookie_life: selected_u32_field(value, 6)?,
            })
        }
        "sctp_adaptation_layer" => {
            selected_record(value, "sctp_setadaptation", 2)?;
            SelectedOpenOption::Adaptation(sys::SetAdaptation {
                adaptation_ind: selected_u32_field(value, 1)?.to_be(),
            })
        }
        "sctp_default_send_param" => {
            SelectedOpenOption::DefaultSend(crate::sctp::selected_sndrcvinfo(value)?)
        }
        "sctp_delayed_ack_time" => {
            selected_record(value, "sctp_assoc_value", 3)?;
            SelectedOpenOption::DelayedAck(sys::AssocValue {
                assoc_id: selected_assoc_field(value, 1, true)?,
                assoc_value: selected_u32_field(value, 2)?,
            })
        }
        "sctp_primary_addr" => {
            selected_record(value, "sctp_prim", 3)?;
            let assoc_id = selected_assoc_field(value, 1, false)?;
            let addr = selected_addr_field(value, 2)?;
            let mut prim = sys::SctpPrim {
                assoc_id,
                addr: [0u8; 128],
            };
            prim.addr = sctp_addr_spec_to_storage(addr.as_ref(), false);
            SelectedOpenOption::PrimaryAddr(prim)
        }
        "sctp_set_peer_primary_addr" => {
            selected_record(value, "sctp_setpeerprim", 3)?;
            let assoc_id = selected_assoc_field(value, 1, false)?;
            let addr = selected_addr_field(value, 2)?;
            let mut prim = sys::SctpSetPeerPrim {
                assoc_id,
                addr: [0u8; 128],
            };
            prim.addr = sctp_addr_spec_to_storage(addr.as_ref(), false);
            SelectedOpenOption::SetPeerPrimaryAddr(prim)
        }
        "sctp_peer_addr_params" => {
            selected_record(value, "sctp_paddrparams", 8)?;
            let assoc_id = selected_assoc_field(value, 1, true)?;
            let address = selected_addr_field(value, 2)?;
            let hbinterval = selected_u32_field(value, 3)?;
            let pathmaxrxt = selected_u16_field(value, 4)?;
            let pathmtu = selected_u32_field(value, 5)?;
            let sackdelay = selected_u32_field(value, 6)?;
            let mut flags = selected_paddrparams_flags(value, 7)?;
            if hbinterval == 0 {
                flags |= sys::SPP_HB_TIME_IS_ZERO;
            }
            let mut params = sys::SctpPaddrParams::default();
            params.set_assoc_id(assoc_id);
            let addr_bytes = sctp_addr_spec_to_storage(address.as_ref(), false);
            params.set_address(&addr_bytes);
            params.set_hbinterval(hbinterval);
            params.set_pathmaxrxt(pathmaxrxt);
            params.set_pathmtu(pathmtu);
            params.set_sackdelay(sackdelay);
            params.set_flags(flags);
            SelectedOpenOption::PeerAddrParams(params)
        }
        _ => return Err(ExceptionSpec::Badarg),
    };
    Ok(option)
}

pub(crate) fn apply_selected_open_option(
    socket: &socket2::Socket,
    option: &SelectedOpenOption,
) -> std::io::Result<()> {
    match option {
        SelectedOpenOption::Int(name, value) => sys::set_int(socket, *name, *value),
        SelectedOpenOption::InitMsg(value) => sys::set_opt(socket, sys::SCTP_INITMSG, value),
        SelectedOpenOption::Events(value) => sys::set_opt(socket, sys::SCTP_EVENTS, value),
        SelectedOpenOption::RtoInfo(value) => sys::set_opt(socket, sys::SCTP_RTOINFO, value),
        SelectedOpenOption::AssocParams(value) => sys::set_opt(socket, sys::SCTP_ASSOCINFO, value),
        SelectedOpenOption::Adaptation(value) => {
            sys::set_opt(socket, sys::SCTP_ADAPTATION_LAYER, value)
        }
        SelectedOpenOption::DefaultSend(value) => {
            sys::set_opt(socket, sys::SCTP_DEFAULT_SEND_PARAM, value)
        }
        SelectedOpenOption::DelayedAck(value) => {
            sys::set_opt(socket, sys::SCTP_DELAYED_ACK_TIME, value)
        }
        SelectedOpenOption::PrimaryAddr(value) => {
            sys::set_opt(socket, sys::SCTP_PRIMARY_ADDR, value)
        }
        SelectedOpenOption::SetPeerPrimaryAddr(value) => {
            sys::set_opt(socket, sys::SCTP_SET_PEER_PRIMARY_ADDR, value)
        }
        SelectedOpenOption::PeerAddrParams(value) => {
            sys::set_opt(socket, sys::SCTP_PEER_ADDR_PARAMS, value)
        }
    }
}

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// getopts
// ---------------------------------------------------------------------------

/// Read one validated fixed-layout SCTP query from the canonical descriptor.
/// Kernel-unavailable values are omitted, as in sctp_get_opts.
pub(crate) fn read_selected_getopt(
    socket: &socket2::Socket,
    name: &str,
    assoc: i32,
    addr: Option<&SctpAddrSpec>,
) -> Result<Option<crate::inet_getopts::Value>, dreamvm_error::YieldingResumeFailure> {
    use crate::inet_getopts::Value;
    let is_ipv6 = socket
        .local_addr()
        .ok()
        .is_some_and(|addr| addr.family() == libc::AF_INET6 as libc::sa_family_t);
    if let Some(SctpAddrSpec::Ip(ip, _)) = addr
        && ip.is_ipv6() != is_ipv6
    {
        return Ok(None);
    }
    let named = |name: &str| {
        Value::Atom(
            erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static SCTP record atom"),
        )
    };
    let pair = Some;
    Ok(match name {
        "sctp_nodelay" => selected_flag(socket, sys::SCTP_NODELAY, pair),
        "sctp_disable_fragments" => selected_flag(socket, sys::SCTP_DISABLE_FRAGMENTS, pair),
        "sctp_i_want_mapped_v4_addr" => {
            selected_flag(socket, sys::SCTP_I_WANT_MAPPED_V4_ADDR, pair)
        }
        "sctp_autoclose" => selected_uint(socket, sys::SCTP_AUTOCLOSE, pair),
        "sctp_maxseg" => selected_uint(socket, sys::SCTP_MAXSEG, pair),
        "sctp_initmsg" => {
            match sys::get_opt::<sys::InitMsg>(socket, sys::SCTP_INITMSG, &sys::InitMsg::default())
            {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_initmsg"),
                    Value::from(v.num_ostreams as i64),
                    Value::from(v.max_instreams as i64),
                    Value::from(v.max_attempts as i64),
                    Value::from(v.max_init_timeo as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_events" => match sys::get_opt::<sys::EventSubscribe>(
            socket,
            sys::SCTP_EVENTS,
            &sys::EventSubscribe::default(),
        ) {
            Ok(v) => pair(Value::tuple(vec![
                named("sctp_event_subscribe"),
                Value::boolean(v.data_io != 0),
                Value::boolean(v.association != 0),
                Value::boolean(v.address != 0),
                Value::boolean(v.send_failure != 0),
                Value::boolean(v.peer_error != 0),
                Value::boolean(v.shutdown != 0),
                Value::boolean(v.partial_delivery != 0),
                Value::boolean(v.adaptation_layer != 0),
                // OTP always reports `authentication_event` as false: the
                // Linux kernel does not implement it.
                Value::boolean(false),
            ])),
            Err(_) => None,
        },
        "sctp_rtoinfo" => {
            let request = sys::RtoInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::RtoInfo>(socket, sys::SCTP_RTOINFO, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_rtoinfo"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.initial as i64),
                    Value::from(v.max as i64),
                    Value::from(v.min as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_associnfo" => {
            let request = sys::AssocParams {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocParams>(socket, sys::SCTP_ASSOCINFO, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_assocparams"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.asocmaxrxt as i64),
                    Value::from(v.number_peer_destinations as i64),
                    Value::from(v.peer_rwnd as i64),
                    Value::from(v.local_rwnd as i64),
                    Value::from(v.cookie_life as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_adaptation_layer" => match sys::get_opt::<sys::SetAdaptation>(
            socket,
            sys::SCTP_ADAPTATION_LAYER,
            &sys::SetAdaptation::default(),
        ) {
            Ok(v) => pair(Value::tuple(vec![
                named("sctp_setadaptation"),
                Value::from(u32::from_be(v.adaptation_ind) as i64),
            ])),
            Err(_) => None,
        },
        "sctp_default_send_param" => {
            let request = sys::SndRcvInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::SndRcvInfo>(socket, sys::SCTP_DEFAULT_SEND_PARAM, &request) {
                Ok(v) => {
                    let mut flags = Vec::new();
                    flags
                        .try_reserve_exact(4)
                        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                    for (bit, name) in [
                        (sys::SCTP_UNORDERED, "unordered"),
                        (sys::SCTP_ADDR_OVER, "addr_over"),
                        (sys::SCTP_ABORT, "abort"),
                        (sys::SCTP_EOF, "eof"),
                    ] {
                        if v.flags & bit != 0 {
                            flags.push(named(name));
                        }
                    }
                    pair(Value::tuple(vec![
                        named("sctp_sndrcvinfo"),
                        Value::from(i64::from(v.stream)),
                        Value::from(i64::from(v.ssn)),
                        Value::List(flags),
                        Value::from(i64::from(u32::from_be(v.ppid))),
                        Value::from(i64::from(v.context)),
                        Value::from(i64::from(v.timetolive)),
                        Value::from(i64::from(v.tsn)),
                        Value::from(i64::from(v.cumtsn)),
                        Value::from(i64::from(v.assoc_id as u32)),
                    ]))
                }
                Err(_) => None,
            }
        }
        "sctp_delayed_ack_time" => {
            let request = sys::AssocValue {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocValue>(socket, sys::SCTP_DELAYED_ACK_TIME, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_assoc_value"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.assoc_value as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_status" => {
            let request = sys::SctpStatus {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::SctpStatus>(socket, sys::SCTP_STATUS, &request) {
                Ok(st) => {
                    let state_atom = match st.state {
                        0 => named("empty"),
                        1 => named("closed"),
                        2 => named("cookie_wait"),
                        3 => named("cookie_echoed"),
                        4 => named("established"),
                        5 => named("shutdown_pending"),
                        6 => named("shutdown_sent"),
                        7 => named("shutdown_received"),
                        8 => named("shutdown_ack_sent"),
                        _ => named("undefined"),
                    };
                    pair(Value::tuple(vec![
                        named("sctp_status"),
                        Value::from(i64::from(st.assoc_id as u32)),
                        state_atom,
                        Value::from(st.rwnd as i64),
                        Value::from(st.unackdata as i64),
                        Value::from(st.penddata as i64),
                        Value::from(st.instrms as i64),
                        Value::from(st.outstrms as i64),
                        Value::from(st.fragmentation_point as i64),
                        decode_sctp_paddrinfo(&st.primary, is_ipv6),
                    ]))
                }
                Err(_) => None,
            }
        }
        "sctp_get_peer_addr_info" => {
            let mut request = sys::SctpPaddrInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            request.address = sctp_paddrinfo_req_address(addr, is_ipv6);
            match sys::get_opt::<sys::SctpPaddrInfo>(socket, sys::SCTP_GET_PEER_ADDR_INFO, &request)
            {
                Ok(info) => pair(decode_sctp_paddrinfo(&info, is_ipv6)),
                Err(_) => None,
            }
        }
        "sctp_primary_addr" => {
            let request = sys::SctpPrim {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::SctpPrim>(socket, sys::SCTP_PRIMARY_ADDR, &request) {
                Ok(prim) => pair(Value::tuple(vec![
                    named("sctp_prim"),
                    Value::from(i64::from(prim.assoc_id as u32)),
                    decode_sctp_addr(&prim.addr, is_ipv6),
                ])),
                Err(_) => None,
            }
        }
        "sctp_peer_addr_params" => {
            let mut request = sys::SctpPaddrParams::default();
            request.set_assoc_id(assoc);
            let req_addr = sctp_addr_spec_to_storage(addr, is_ipv6);
            request.set_address(&req_addr);
            match sys::get_opt::<sys::SctpPaddrParams>(socket, sys::SCTP_PEER_ADDR_PARAMS, &request)
            {
                Ok(params) => {
                    let mut flags = Vec::new();
                    flags
                        .try_reserve_exact(7)
                        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                    let fl = params.flags();
                    if fl & sys::SPP_HB_ENABLE != 0 {
                        flags.push(named("hb_enable"));
                    }
                    if fl & sys::SPP_HB_DISABLE != 0 {
                        flags.push(named("hb_disable"));
                    }
                    if fl & sys::SPP_HB_DEMAND != 0 {
                        flags.push(named("hb_demand"));
                    }
                    if fl & sys::SPP_PMTUD_ENABLE != 0 {
                        flags.push(named("pmtud_enable"));
                    }
                    if fl & sys::SPP_PMTUD_DISABLE != 0 {
                        flags.push(named("pmtud_disable"));
                    }
                    if fl & sys::SPP_SACKDELAY_ENABLE != 0 {
                        flags.push(named("sackdelay_enable"));
                    }
                    if fl & sys::SPP_SACKDELAY_DISABLE != 0 {
                        flags.push(named("sackdelay_disable"));
                    }
                    pair(Value::tuple(vec![
                        named("sctp_paddrparams"),
                        Value::from(i64::from(params.assoc_id() as u32)),
                        decode_sctp_addr(params.address(), is_ipv6),
                        Value::from(params.hbinterval() as i64),
                        Value::from(params.pathmaxrxt() as i64),
                        Value::from(params.pathmtu() as i64),
                        Value::from(params.sackdelay() as i64),
                        Value::List(flags),
                    ]))
                }
                Err(_) => None,
            }
        }
        _ => None,
    })
}

fn selected_flag(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(crate::inet_getopts::Value) -> Option<crate::inet_getopts::Value>,
) -> Option<crate::inet_getopts::Value> {
    sys::get_opt::<i32>(socket, name, &0)
        .ok()
        .and_then(|value| pair(crate::inet_getopts::Value::boolean(value != 0)))
}
fn selected_uint(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(crate::inet_getopts::Value) -> Option<crate::inet_getopts::Value>,
) -> Option<crate::inet_getopts::Value> {
    sys::get_opt::<i32>(socket, name, &0)
        .ok()
        .and_then(|value| pair(crate::inet_getopts::Value::from(i64::from(value))))
}
