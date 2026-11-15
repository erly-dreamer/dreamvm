//! Destination-scoped term construction shared by selected inet traps.

use std::net::IpAddr;

use dreamvm_bif_traits::{NativeBuild, NativeBuilt};
use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, ResourceRef, TermBuilder,
};
use erly_symbols::Atom;

use crate::http_parser::{HttpParsed, HttpUri, HttpVersion};
use dreamvm_resources::socket_delivery::{
    SctpAddrState, SctpAssocState, SctpEvent, SctpMsgFlag, SctpSndRcvInfo,
};

/// The construction operations the SCTP encoders need, shared by the
/// resumed-trap [`TermBuilder`] and the immediate [`NativeBuild`] so each
/// record and event is encoded once.
pub(crate) trait TermSink<'build> {
    type Value: Copy;
    fn atom_named(
        &mut self,
        name: &'static str,
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn nil(&mut self) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn cons(
        &mut self,
        head: Self::Value,
        tail: Self::Value,
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn tuple(&mut self, fields: &[Self::Value])
    -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection>;
}

impl<'build> TermSink<'build> for TermBuilder<'build> {
    type Value = BuiltTerm<'build>;
    fn atom_named(
        &mut self,
        name: &'static str,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(Atom::known(name))
    }
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        TermBuilder::small(self, value)
    }
    fn nil(&mut self) -> Result<Self::Value, RegionSetTermBuildRejection> {
        TermBuilder::nil(self)
    }
    fn cons(
        &mut self,
        head: Self::Value,
        tail: Self::Value,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        TermBuilder::cons(self, head, tail)
    }
    fn tuple(
        &mut self,
        fields: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        TermBuilder::tuple(self, fields)
    }
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        TermBuilder::binary(self, OwnedBinaryBytes::from_vec(bytes))
    }
}

impl<'build> TermSink<'build> for NativeBuild<'_, 'build> {
    type Value = NativeBuilt<'build>;
    fn atom_named(
        &mut self,
        name: &'static str,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(Atom::known(name))
    }
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        NativeBuild::small(self, value)
    }
    fn nil(&mut self) -> Result<Self::Value, RegionSetTermBuildRejection> {
        NativeBuild::nil(self)
    }
    fn cons(
        &mut self,
        head: Self::Value,
        tail: Self::Value,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        NativeBuild::cons(self, head, tail)
    }
    fn tuple(
        &mut self,
        fields: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        NativeBuild::tuple(self, fields)
    }
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        NativeBuild::binary(self, bytes)
    }
}

pub(crate) fn list<'build, B: TermSink<'build>>(
    builder: &mut B,
    fields: &[B::Value],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for field in fields.iter().rev().copied() {
        tail = builder.cons(field, tail)?;
    }
    Ok(tail)
}

pub(crate) fn charlist_onto<'build, B: TermSink<'build>>(
    builder: &mut B,
    bytes: &[u8],
    mut tail: B::Value,
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let mut cached_smalls: [Option<B::Value>; 256] = [None; 256];
    for byte in bytes.iter().rev().copied() {
        let idx = usize::from(byte);
        let head = match cached_smalls[idx] {
            Some(head) => head,
            None => {
                let head = builder.small(i64::from(byte))?;
                cached_smalls[idx] = Some(head);
                head
            }
        };
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

pub(crate) fn charlist<'build, B: TermSink<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let tail = builder.nil()?;
    charlist_onto(builder, bytes, tail)
}

pub(crate) fn ip<'build, B: TermSink<'build>>(
    builder: &mut B,
    address: IpAddr,
) -> Result<B::Value, RegionSetTermBuildRejection> {
    match address {
        IpAddr::V4(address) => {
            let octets = address.octets();
            let fields = [
                builder.small(i64::from(octets[0]))?,
                builder.small(i64::from(octets[1]))?,
                builder.small(i64::from(octets[2]))?,
                builder.small(i64::from(octets[3]))?,
            ];
            builder.tuple(&fields)
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            let fields = [
                builder.small(i64::from(segments[0]))?,
                builder.small(i64::from(segments[1]))?,
                builder.small(i64::from(segments[2]))?,
                builder.small(i64::from(segments[3]))?,
                builder.small(i64::from(segments[4]))?,
                builder.small(i64::from(segments[5]))?,
                builder.small(i64::from(segments[6]))?,
                builder.small(i64::from(segments[7]))?,
            ];
            builder.tuple(&fields)
        }
    }
}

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

pub(crate) fn binary<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Vec<u8>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.binary(OwnedBinaryBytes::from_vec(bytes))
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
    value: Vec<u8>,
    binary_mode: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    if binary_mode {
        binary(builder, value)
    } else {
        charlist(builder, &value)
    }
}

pub(crate) fn binary_with_header<'build>(
    builder: &mut TermBuilder<'build>,
    mut value: Vec<u8>,
    header: u32,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let header = header as usize;
    if header == 0 {
        return binary(builder, value);
    }
    if header > value.len() {
        return charlist(builder, &value);
    }
    if header <= 16 {
        let mut prefix = [0_u8; 16];
        prefix[..header].copy_from_slice(&value[..header]);
        value.drain(..header);
        let tail = binary(builder, value)?;
        return charlist_onto(builder, &prefix[..header], tail);
    }
    let tail = value.split_off(header);
    let tail = binary(builder, tail)?;
    charlist_onto(builder, &value, tail)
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
            let path = bytes(builder, path, binary_mode)?;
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
            let host = bytes(builder, host, binary_mode)?;
            let port = match port {
                Some(port) => builder.small(i64::from(port))?,
                None => atom(builder, "undefined")?,
            };
            let path = bytes(builder, path, binary_mode)?;
            tuple(builder, &[tag, scheme, host, port, path])
        }
        HttpUri::Scheme { scheme, rest } => {
            let tag = atom(builder, "scheme")?;
            let scheme = bytes(builder, scheme, binary_mode)?;
            let rest = bytes(builder, rest, binary_mode)?;
            tuple(builder, &[tag, scheme, rest])
        }
        HttpUri::String(value) => bytes(builder, value, binary_mode),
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
                Err(method) => bytes(builder, method, binary_mode)?,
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
            let phrase = bytes(builder, phrase, binary_mode)?;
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
                Err(name) => (builder.small(0)?, bytes(builder, name, binary_mode)?),
            };
            let reserved = bytes(builder, reserved, binary_mode)?;
            let value = bytes(builder, value, binary_mode)?;
            tuple(builder, &[tag, field_num, field, reserved, value])
        }
        HttpParsed::Eoh => atom(builder, "http_eoh"),
        HttpParsed::Error(line) => {
            let tag = atom(builder, "http_error")?;
            let line = bytes(builder, line, binary_mode)?;
            tuple(builder, &[tag, line])
        }
    }
}

pub(crate) fn sctp_info<'build, B: TermSink<'build>>(
    builder: &mut B,
    info: SctpSndRcvInfo,
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let mut flags = Vec::new();
    flags
        .try_reserve_exact(info.flags.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for flag in info.flags {
        flags.push(builder.atom_named(match flag {
            SctpMsgFlag::Unordered => "unordered",
            SctpMsgFlag::AddrOver => "addr_over",
            SctpMsgFlag::Abort => "abort",
            SctpMsgFlag::Eof => "eof",
        })?);
    }
    let tag = builder.atom_named("sctp_sndrcvinfo")?;
    let stream = builder.small(i64::from(info.stream))?;
    let ssn = builder.small(i64::from(info.ssn))?;
    let flags = list(builder, &flags)?;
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

pub(crate) fn sctp_event<'build, B: TermSink<'build>>(
    builder: &mut B,
    event: SctpEvent,
) -> Result<B::Value, RegionSetTermBuildRejection> {
    match event {
        SctpEvent::AssocChange {
            state,
            error,
            outbound_streams,
            inbound_streams,
            assoc_id,
        } => {
            let tag = builder.atom_named("sctp_assoc_change")?;
            let state = builder.atom_named(match state {
                SctpAssocState::CommUp => "comm_up",
                SctpAssocState::CommLost => "comm_lost",
                SctpAssocState::Restart => "restart",
                SctpAssocState::ShutdownComp => "shutdown_comp",
                SctpAssocState::CantAssoc => "cant_assoc",
            })?;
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
            let tag = builder.atom_named("sctp_paddr_change")?;
            let address = match addr {
                Some(address) => {
                    let ip = ip(builder, address.ip())?;
                    let port = builder.small(i64::from(address.port()))?;
                    builder.tuple(&[ip, port])?
                }
                None => builder.nil()?,
            };
            let state = builder.atom_named(match state {
                SctpAddrState::Available => "addr_available",
                SctpAddrState::Unreachable => "addr_unreachable",
                SctpAddrState::Removed => "addr_removed",
                SctpAddrState::Added => "addr_added",
                SctpAddrState::MadePrim => "addr_made_prim",
                SctpAddrState::Confirmed => "addr_confirmed",
            })?;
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
            let tag = builder.atom_named("sctp_send_failed")?;
            let data_sent = builder.atom_named(if data_sent { "true" } else { "false" })?;
            let error = builder.small(i64::from(error))?;
            let info = sctp_info(builder, info)?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let data = builder.binary(data)?;
            builder.tuple(&[tag, data_sent, error, info, assoc_id, data])
        }
        SctpEvent::RemoteError {
            error,
            assoc_id,
            causes,
        } => {
            let tag = builder.atom_named("sctp_remote_error")?;
            let error = builder.small(i64::from(error))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(causes.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for cause in causes {
                values.push(builder.small(i64::from(cause))?);
            }
            let causes = list(builder, &values)?;
            builder.tuple(&[tag, error, assoc_id, causes])
        }
        SctpEvent::ShutdownEvent { assoc_id } => {
            let tag = builder.atom_named("sctp_shutdown_event")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, assoc_id])
        }
        SctpEvent::AdaptationEvent {
            adaptation_ind,
            assoc_id,
        } => {
            let tag = builder.atom_named("sctp_adaptation_event")?;
            let adaptation_ind = builder.small(i64::from(adaptation_ind))?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, adaptation_ind, assoc_id])
        }
        SctpEvent::PdapiEvent { assoc_id } => {
            let tag = builder.atom_named("sctp_pdapi_event")?;
            let reason = builder.atom_named("partial_delivery_aborted")?;
            let assoc_id = builder.small(i64::from(assoc_id))?;
            builder.tuple(&[tag, reason, assoc_id])
        }
    }
}

#[cfg(test)]
mod sctp_encoder_tests {
    use super::*;
    use dreamvm_term::{PreparedTermBuildPlan, VmIdentityDomain, VmIdentityRuntimeOwner};

    /// Records every construction as a printable tree so the shared encoders
    /// can be compared with the OTP record layouts without a heap.
    #[derive(Default)]
    struct Recorder {
        nodes: Vec<String>,
    }

    impl Recorder {
        fn push(&mut self, text: String) -> Result<usize, RegionSetTermBuildRejection> {
            self.nodes.push(text);
            Ok(self.nodes.len() - 1)
        }
    }

    impl TermSink<'_> for Recorder {
        type Value = usize;
        fn atom_named(&mut self, name: &'static str) -> Result<usize, RegionSetTermBuildRejection> {
            self.push(name.to_string())
        }
        fn small(&mut self, value: i64) -> Result<usize, RegionSetTermBuildRejection> {
            self.push(value.to_string())
        }
        fn nil(&mut self) -> Result<usize, RegionSetTermBuildRejection> {
            self.push("[]".to_string())
        }
        fn cons(&mut self, head: usize, tail: usize) -> Result<usize, RegionSetTermBuildRejection> {
            let tail = &self.nodes[tail];
            let text = match tail.strip_prefix('[') {
                Some("]") => format!("[{}]", self.nodes[head]),
                Some(rest) => format!("[{},{}", self.nodes[head], rest),
                None => unreachable!("sctp encoders only build proper lists"),
            };
            self.push(text)
        }
        fn tuple(&mut self, fields: &[usize]) -> Result<usize, RegionSetTermBuildRejection> {
            let fields: Vec<&str> = fields.iter().map(|i| self.nodes[*i].as_str()).collect();
            self.push(format!("{{{}}}", fields.join(",")))
        }
        fn binary(&mut self, bytes: Vec<u8>) -> Result<usize, RegionSetTermBuildRejection> {
            let bytes: Vec<String> = bytes.iter().map(u8::to_string).collect();
            self.push(format!("<<{}>>", bytes.join(",")))
        }
    }

    fn info() -> SctpSndRcvInfo {
        SctpSndRcvInfo {
            stream: 1,
            ssn: 2,
            flags: vec![SctpMsgFlag::Unordered, SctpMsgFlag::Eof],
            ppid: 3,
            context: 4,
            timetolive: 5,
            tsn: 6,
            cumtsn: 7,
            assoc_id: 8,
        }
    }

    fn events() -> Vec<SctpEvent> {
        vec![
            SctpEvent::AssocChange {
                state: SctpAssocState::CommUp,
                error: 0,
                outbound_streams: 10,
                inbound_streams: 11,
                assoc_id: 9,
            },
            SctpEvent::PaddrChange {
                addr: Some("10.0.0.1:2905".parse().unwrap()),
                state: SctpAddrState::Available,
                error: 0,
                assoc_id: 9,
            },
            SctpEvent::SendFailed {
                data_sent: false,
                error: 2,
                info: info(),
                assoc_id: 9,
                data: vec![1, 2, 3],
            },
        ]
    }

    fn render(
        build: impl FnOnce(&mut Recorder) -> Result<usize, RegionSetTermBuildRejection>,
    ) -> String {
        let mut recorder = Recorder::default();
        let root = build(&mut recorder).expect("recorder never rejects");
        recorder.nodes[root].clone()
    }

    /// `inet_sctp.hrl`: `#sctp_sndrcvinfo{stream, ssn, flags, ppid, context,
    /// timetolive, tsn, cumtsn, assoc_id}`.
    #[test]
    fn sndrcvinfo_matches_the_otp_record() {
        assert_eq!(
            render(|sink| sctp_info(sink, info())),
            "{sctp_sndrcvinfo,1,2,[unordered,eof],3,4,5,6,7,8}"
        );
    }

    /// `#sctp_assoc_change{state, error, outbound_streams, inbound_streams,
    /// assoc_id}`, `#sctp_paddr_change{addr, state, error, assoc_id}` with the
    /// address as `{IP, Port}`, and `#sctp_send_failed{flags, error, info,
    /// assoc_id, data}`.
    #[test]
    fn events_match_the_otp_records() {
        let rendered: Vec<String> = events()
            .into_iter()
            .map(|event| render(|sink| sctp_event(sink, event)))
            .collect();
        assert_eq!(
            rendered,
            [
                "{sctp_assoc_change,comm_up,0,10,11,9}",
                "{sctp_paddr_change,{{10,0,0,1},2905},addr_available,0,9}",
                "{sctp_send_failed,false,2,{sctp_sndrcvinfo,1,2,[unordered,eof],3,4,5,6,7,8},9,<<1,2,3>>}",
            ]
        );
    }

    /// The same encoders drive the real resumed-trap builder: every
    /// representative record builds into a destination term.
    #[test]
    fn term_builder_sink_builds_every_representative_term() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        for event in events() {
            let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let term = sctp_event(builder, event)?;
                builder.select_result(term)
            })
            .expect("the plan builds");
            let _built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
                Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
            })
            .unwrap_or_else(|failure| panic!("the destination build failed: {failure:?}"));
        }
    }
}
