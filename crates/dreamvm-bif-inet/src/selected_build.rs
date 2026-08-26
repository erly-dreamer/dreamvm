//! Destination-scoped term construction shared by selected inet traps.

use std::net::IpAddr;

use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, ResourceRef, TermBuilder,
};
use erly_symbols::Atom;

use crate::http_parser::{HttpParsed, HttpUri, HttpVersion};
use dreamvm_resources::socket_delivery::{
    SctpAddrState, SctpAssocState, SctpEvent, SctpMsgFlag, SctpSndRcvInfo,
};

pub(crate) type BuildResult = Result<(), RegionSetTermBuildRejection>;

pub(crate) fn atom<'build>(
    builder: &mut TermBuilder<'build>,
    name: &'static str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.atom(Atom::known(name))
}

pub(crate) fn tuple<'build>(
    builder: &mut TermBuilder<'build>,
    fields: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.tuple(fields)
}

pub(crate) fn list<'build>(
    builder: &mut TermBuilder<'build>,
    fields: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for field in fields.iter().rev().copied() {
        tail = builder.cons(field, tail)?;
    }
    Ok(tail)
}

pub(crate) fn charlist<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for byte in bytes.iter().rev().copied() {
        let head = builder.small(i64::from(byte))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

pub(crate) fn binary<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Vec<u8>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.binary(OwnedBinaryBytes::from_vec(bytes))
}

pub(crate) fn ip<'build>(
    builder: &mut TermBuilder<'build>,
    address: IpAddr,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut fields = Vec::with_capacity(if address.is_ipv4() { 4 } else { 8 });
    match address {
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
    tuple(builder, &fields)
}

pub(crate) fn ok<'build>(
    builder: &mut TermBuilder<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    atom(builder, "ok")
}

pub(crate) fn ok_value<'build>(
    builder: &mut TermBuilder<'build>,
    value: BuiltTerm<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let ok = ok(builder)?;
    tuple(builder, &[ok, value])
}

pub(crate) fn error<'build>(
    builder: &mut TermBuilder<'build>,
    reason: Atom,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let error = atom(builder, "error")?;
    let reason = builder.atom(reason)?;
    tuple(builder, &[error, reason])
}

pub(crate) fn error_value<'build>(
    builder: &mut TermBuilder<'build>,
    value: BuiltTerm<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let error = atom(builder, "error")?;
    tuple(builder, &[error, value])
}

pub(crate) fn resource_result<'build>(
    builder: &mut TermBuilder<'build>,
    resource: ResourceRef,
) -> BuildResult {
    let resource = builder.resource(resource)?;
    let result = ok_value(builder, resource)?;
    builder.select_result(result)
}

pub(crate) fn atom_result(builder: &mut TermBuilder<'_>, value: Atom) -> BuildResult {
    let value = builder.atom(value)?;
    builder.select_result(value)
}

pub(crate) fn error_result(builder: &mut TermBuilder<'_>, reason: Atom) -> BuildResult {
    let result = error(builder, reason)?;
    builder.select_result(result)
}

pub(crate) fn bytes<'build>(
    builder: &mut TermBuilder<'build>,
    value: &[u8],
    binary_mode: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    if binary_mode {
        binary(builder, value.to_vec())
    } else {
        charlist(builder, value)
    }
}

pub(crate) fn binary_with_header<'build>(
    builder: &mut TermBuilder<'build>,
    value: Vec<u8>,
    header: u32,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let header = header as usize;
    if header == 0 {
        return binary(builder, value);
    }
    if header > value.len() {
        return charlist(builder, &value);
    }
    let mut tail = binary(builder, value[header..].to_vec())?;
    for byte in value[..header].iter().rev().copied() {
        let head = builder.small(i64::from(byte))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

fn http_version<'build>(
    builder: &mut TermBuilder<'build>,
    version: HttpVersion,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let major = builder.small(i64::from(version.major))?;
    let minor = builder.small(i64::from(version.minor))?;
    tuple(builder, &[major, minor])
}

fn http_uri<'build>(
    builder: &mut TermBuilder<'build>,
    uri: HttpUri,
    binary_mode: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match uri {
        HttpUri::Star => atom(builder, "*"),
        HttpUri::AbsPath(path) => {
            let tag = atom(builder, "abs_path")?;
            let path = bytes(builder, &path, binary_mode)?;
            tuple(builder, &[tag, path])
        }
        HttpUri::AbsoluteUri {
            https,
            host,
            port,
            path,
        } => {
            let tag = atom(builder, "absoluteURI")?;
            let scheme = atom(builder, if https { "https" } else { "http" })?;
            let host = bytes(builder, &host, binary_mode)?;
            let port = match port {
                Some(port) => builder.small(i64::from(port))?,
                None => atom(builder, "undefined")?,
            };
            let path = bytes(builder, &path, binary_mode)?;
            tuple(builder, &[tag, scheme, host, port, path])
        }
        HttpUri::Scheme { scheme, rest } => {
            let tag = atom(builder, "scheme")?;
            let scheme = bytes(builder, &scheme, binary_mode)?;
            let rest = bytes(builder, &rest, binary_mode)?;
            tuple(builder, &[tag, scheme, rest])
        }
        HttpUri::String(value) => bytes(builder, &value, binary_mode),
    }
}

pub(crate) fn http<'build>(
    builder: &mut TermBuilder<'build>,
    parsed: HttpParsed,
    binary_mode: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match parsed {
        HttpParsed::Request {
            method,
            uri,
            version,
        } => {
            let tag = atom(builder, "http_request")?;
            let method = match method {
                Ok(method) => builder.atom(Atom::known(method))?,
                Err(method) => bytes(builder, &method, binary_mode)?,
            };
            let uri = http_uri(builder, uri, binary_mode)?;
            let version = http_version(builder, version)?;
            tuple(builder, &[tag, method, uri, version])
        }
        HttpParsed::Response {
            version,
            status,
            phrase,
        } => {
            let tag = atom(builder, "http_response")?;
            let version = http_version(builder, version)?;
            let status = builder.small(i64::from(status))?;
            let phrase = bytes(builder, &phrase, binary_mode)?;
            tuple(builder, &[tag, version, status, phrase])
        }
        HttpParsed::Header {
            field,
            reserved,
            value,
        } => {
            let tag = atom(builder, "http_header")?;
            let (field_num, field) = match field {
                Ok((number, name)) => (
                    builder.small(number as i64)?,
                    builder.atom(Atom::known(name))?,
                ),
                Err(name) => (builder.small(0)?, bytes(builder, &name, binary_mode)?),
            };
            let reserved = bytes(builder, &reserved, binary_mode)?;
            let value = bytes(builder, &value, binary_mode)?;
            tuple(builder, &[tag, field_num, field, reserved, value])
        }
        HttpParsed::Eoh => atom(builder, "http_eoh"),
        HttpParsed::Error(line) => {
            let tag = atom(builder, "http_error")?;
            let line = bytes(builder, &line, binary_mode)?;
            tuple(builder, &[tag, line])
        }
    }
}

pub(crate) fn sctp_info<'build>(
    builder: &mut TermBuilder<'build>,
    info: SctpSndRcvInfo,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut flags = Vec::with_capacity(info.flags.len());
    for flag in info.flags {
        flags.push(atom(
            builder,
            match flag {
                SctpMsgFlag::Unordered => "unordered",
                SctpMsgFlag::AddrOver => "addr_over",
                SctpMsgFlag::Abort => "abort",
                SctpMsgFlag::Eof => "eof",
            },
        )?);
    }
    let tag = atom(builder, "sctp_sndrcvinfo")?;
    let stream = builder.small(i64::from(info.stream))?;
    let ssn = builder.small(i64::from(info.ssn))?;
    let flags = list(builder, &flags)?;
    let ppid = builder.small(i64::from(info.ppid))?;
    let context = builder.small(i64::from(info.context))?;
    let timetolive = builder.small(i64::from(info.timetolive))?;
    let tsn = builder.small(i64::from(info.tsn))?;
    let cumtsn = builder.small(i64::from(info.cumtsn))?;
    let assoc_id = builder.small(i64::from(info.assoc_id))?;
    tuple(
        builder,
        &[
            tag, stream, ssn, flags, ppid, context, timetolive, tsn, cumtsn, assoc_id,
        ],
    )
}

pub(crate) fn sctp_event<'build>(
    builder: &mut TermBuilder<'build>,
    event: SctpEvent,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match event {
        SctpEvent::AssocChange {
            state,
            error,
            outbound_streams,
            inbound_streams,
            assoc_id,
        } => {
            let tag = atom(builder, "sctp_assoc_change")?;
            let state = atom(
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
            tuple(
                builder,
                &[
                    tag,
                    state,
                    error,
                    outbound_streams,
                    inbound_streams,
                    assoc_id,
                ],
            )
        }
        SctpEvent::PaddrChange {
            addr,
            state,
            error,
            assoc_id,
        } => {
            let tag = atom(builder, "sctp_paddr_change")?;
            let address = match addr {
                Some(address) => {
                    let ip = ip(builder, address.ip())?;
                    let port = builder.small(i64::from(address.port()))?;
                    tuple(builder, &[ip, port])?
                }
                None => builder.nil()?,
            };
            let state = atom(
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
            tuple(builder, &[tag, address, state, error, assoc_id])
        }
        SctpEvent::SendFailed {
            data_sent,
            error,
            info,
            assoc_id,
            data,
        } => {
            let tag = atom(builder, "sctp_send_failed")?;
            let data_sent = atom(builder, if data_sent { "true" } else { "false" })?;
            let error = builder.small(i64::from(error))?;
            let info = sctp_info(builder, info)?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let data = binary(builder, data)?;
            tuple(builder, &[tag, data_sent, error, info, assoc_id, data])
        }
        SctpEvent::RemoteError {
            error,
            assoc_id,
            causes,
        } => {
            let tag = atom(builder, "sctp_remote_error")?;
            let error = builder.small(i64::from(error))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let mut values = Vec::with_capacity(causes.len());
            for cause in causes {
                values.push(builder.small(i64::from(cause))?);
            }
            let causes = list(builder, &values)?;
            tuple(builder, &[tag, error, assoc_id, causes])
        }
        SctpEvent::ShutdownEvent { assoc_id } => {
            let tag = atom(builder, "sctp_shutdown_event")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            tuple(builder, &[tag, assoc_id])
        }
        SctpEvent::AdaptationEvent {
            adaptation_ind,
            assoc_id,
        } => {
            let tag = atom(builder, "sctp_adaptation_event")?;
            let adaptation_ind = builder.small(i64::from(adaptation_ind))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            tuple(builder, &[tag, adaptation_ind, assoc_id])
        }
        SctpEvent::PdapiEvent { assoc_id } => {
            let tag = atom(builder, "sctp_pdapi_event")?;
            let reason = atom(builder, "partial_delivery_aborted")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            tuple(builder, &[tag, reason, assoc_id])
        }
    }
}
