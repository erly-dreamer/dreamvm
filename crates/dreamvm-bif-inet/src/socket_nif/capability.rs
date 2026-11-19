//! `supports`, `is_supported`, `info` and `use_registry`.

use super::option_tables::UNIMPLEMENTED_SCTP_OPTIONS;
use super::*;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// prim_socket capability queries
// ---------------------------------------------------------------------------

/// One protocol-database entry: the name followed by its aliases, and the
/// protocol number.
pub(crate) type ProtocolEntry = (Vec<String>, i32);

/// Protocols the host knows, as OTP's `esock_supports_protocols` reports them:
/// built-in defaults followed by the reverse host enumeration. Duplicate
/// numeric entries retain their name lists for prim_socket's merge. The sctp
/// default exists only when the host can open an SCTP socket, as OTP's exists
/// only in an SCTP build.
pub(crate) fn host_protocols() -> &'static [ProtocolEntry] {
    static TABLE: OnceLock<Vec<ProtocolEntry>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let text = std::fs::read_to_string("/etc/protocols").unwrap_or_default();
        protocol_table(&text, protocol_defaults())
    })
}

fn protocol_defaults() -> impl Iterator<Item = (&'static str, i32)> {
    [
        ("ip", libc::IPPROTO_IP),
        ("ipv6", libc::IPPROTO_IPV6),
        ("tcp", libc::IPPROTO_TCP),
        ("udp", libc::IPPROTO_UDP),
        ("sctp", IPPROTO_SCTP),
        ("igmp", libc::IPPROTO_IGMP),
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "hurd"))]
        ("mptcp", libc::IPPROTO_MPTCP),
    ]
    .into_iter()
    .filter(|(name, _)| *name != "sctp" || host_supports_sctp())
}

fn protocol_table(
    text: &str,
    defaults: impl IntoIterator<Item = (&'static str, i32)>,
) -> Vec<ProtocolEntry> {
    let mut entries: Vec<_> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('#').next()?.split_whitespace();
            let name = fields.next()?;
            let number = fields.next()?.parse().ok()?;
            let names = std::iter::once(name)
                .chain(fields.rev())
                .map(str::to_owned)
                .collect();
            Some((names, number))
        })
        .collect();
    // esock_supports_protocols prepends each host row and then each default.
    // prim_socket:merge_values appends duplicate numeric name lists in this
    // order, while the last duplicate atom-to-number mapping wins.
    entries.reverse();
    for (name, number) in defaults {
        entries.insert(0, (vec![name.to_owned()], number));
    }
    entries
}

/// Every protocol name the host database or the defaults provide.
pub(crate) fn supported_protocols() -> Vec<String> {
    let mut names: Vec<_> = host_protocols()
        .iter()
        .flat_map(|(names, _)| names.iter().cloned())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The result category is detached scalar metadata; the builder creates every
/// capability tuple under the exact selected destination owner.
pub(super) enum SelectedCapabilityQuery {
    Features { sctp: bool },
    Protocols(Vec<String>),
    Options,
    OptionsLevel(Atom),
    MsgFlags,
    IoctlRequests,
    IoctlFlags,
    Empty,
}

pub(super) enum SelectedCapabilityName {
    Atom(&'static str),
    Option(&'static str, &'static str),
}

pub(super) fn selected_capability_cons<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: SelectedCapabilityName,
    supported: bool,
    tail: NativeBuilt<'build>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let name = match name {
        SelectedCapabilityName::Atom(name) => builder.atom(Atom::known(name))?,
        SelectedCapabilityName::Option(level, option) => {
            let level = builder.atom(Atom::known(level))?;
            let option = builder.atom(Atom::known(option))?;
            builder.tuple(&[level, option])?
        }
    };
    let supported = builder.atom(Atom::known(if supported { "true" } else { "false" }))?;
    let pair = builder.tuple(&[name, supported])?;
    builder.cons(pair, tail)
}

pub(super) fn selected_capability_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    query: SelectedCapabilityQuery,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        match query {
            SelectedCapabilityQuery::Features { sctp } => {
                for (name, supported) in [
                    ("sctp", sctp),
                    ("ipv6", true),
                    ("local", true),
                    ("netns", false),
                    ("sendfile", true),
                ]
                .into_iter()
                .rev()
                {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        supported,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::Protocols(names) => {
                for name in names.iter().rev() {
                    let name =
                        builder.atom(Atom::from_utf8(name.as_bytes()).expect("protocol name"))?;
                    let supported = builder.atom(Atom::known("true"))?;
                    let pair = builder.tuple(&[name, supported])?;
                    list = builder.cons(pair, list)?;
                }
            }
            SelectedCapabilityQuery::Options => {
                for (level, _) in OPTION_LEVELS.iter().rev() {
                    if *level == "sctp" {
                        for name in UNIMPLEMENTED_SCTP_OPTIONS.iter().rev() {
                            list = selected_capability_cons(
                                builder,
                                SelectedCapabilityName::Option(level, name),
                                false,
                                list,
                            )?;
                        }
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Option(level, "peer_addr_params"),
                            false,
                            list,
                        )?;
                    }
                    for name in supported_option_names(level).into_iter().rev() {
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Option(level, name),
                            true,
                            list,
                        )?;
                    }
                }
            }
            SelectedCapabilityQuery::OptionsLevel(level) => {
                if let Some((level, _)) = OPTION_LEVELS
                    .iter()
                    .find(|(candidate, _)| *candidate == level.as_str())
                {
                    if *level == "sctp" {
                        for name in UNIMPLEMENTED_SCTP_OPTIONS.iter().rev() {
                            list = selected_capability_cons(
                                builder,
                                SelectedCapabilityName::Atom(name),
                                false,
                                list,
                            )?;
                        }
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Atom("peer_addr_params"),
                            false,
                            list,
                        )?;
                    }
                    for name in supported_option_names(level).into_iter().rev() {
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Atom(name),
                            true,
                            list,
                        )?;
                    }
                }
            }
            SelectedCapabilityQuery::MsgFlags => {
                for (name, value) in MSG_FLAG_TABLE.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        *value != 0,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::IoctlRequests => {
                for (name, _, _) in socket_ioctl::IOCTL_REQUESTS.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        true,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::IoctlFlags => {
                for (name, bit) in socket_ioctl::IOCTL_FLAGS.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        *bit != 0,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::Empty => {}
        }
        builder.select(list)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// The raw `nif_supports/1` answers are consumed by `prim_socket:init/0`
/// before the boot script. Unlike public `supports/1`, these values contain
/// the host numbers that `prim_socket.erl` stores in `persistent_term`.
pub(super) fn selected_nif_support_pair<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: &'static str,
    number: i64,
    tail: NativeBuilt<'build>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let name = builder.atom(Atom::known(name))?;
    let number = builder.signed_integer(number)?;
    let pair = builder.tuple(&[name, number])?;
    builder.cons(pair, tail)
}

pub(crate) fn host_supports_sctp_for_core() -> bool {
    host_supports_sctp()
}

pub(crate) fn selected_nif_option_number(level: &str, name: &str) -> Option<i32> {
    if let Some(option) = find_plain_option(level, name) {
        return Some(option.sys_opt);
    }
    // These are the structured options hosted outside PLAIN_*_OPTIONS.
    // The numbers are the same kernel options used by their set/get arms.
    #[cfg(target_os = "linux")]
    {
        match (level, name) {
            ("socket", "domain") => Some(libc::SO_DOMAIN),
            ("socket", "linger") => Some(libc::SO_LINGER),
            ("socket", "protocol") => Some(libc::SO_PROTOCOL),
            ("socket", "type") => Some(libc::SO_TYPE),
            ("ip", "add_membership") => Some(libc::IP_ADD_MEMBERSHIP),
            ("ip", "add_source_membership") => Some(libc::IP_ADD_SOURCE_MEMBERSHIP),
            ("ip", "block_source") => Some(libc::IP_BLOCK_SOURCE),
            ("ip", "drop_membership") => Some(libc::IP_DROP_MEMBERSHIP),
            ("ip", "drop_source_membership") => Some(libc::IP_DROP_SOURCE_MEMBERSHIP),
            ("ip", "msfilter") => Some(libc::IP_MSFILTER),
            ("ip", "mtu_discover") => Some(libc::IP_MTU_DISCOVER),
            ("ip", "multicast_if") => Some(libc::IP_MULTICAST_IF),
            ("ip", "pktoptions") => Some(libc::IP_PKTOPTIONS),
            ("ip", "tos") => Some(libc::IP_TOS),
            ("ip", "unblock_source") => Some(libc::IP_UNBLOCK_SOURCE),
            ("ipv6", "add_membership") => Some(libc::IPV6_ADD_MEMBERSHIP),
            ("ipv6", "addrform") => Some(libc::IPV6_ADDRFORM),
            ("ipv6", "drop_membership") => Some(libc::IPV6_DROP_MEMBERSHIP),
            ("ipv6", "mtu_discover") => Some(libc::IPV6_MTU_DISCOVER),
            ("ipv6", "multicast_hops") => Some(libc::IPV6_MULTICAST_HOPS),
            ("ipv6", "unicast_hops") => Some(libc::IPV6_UNICAST_HOPS),
            ("sctp", "adaptation_layer") => Some(crate::sctp_sys::SCTP_ADAPTATION_LAYER),
            ("sctp", "associnfo") => Some(crate::sctp_sys::SCTP_ASSOCINFO),
            ("sctp", "default_send_param") => Some(crate::sctp_sys::SCTP_DEFAULT_SEND_PARAM),
            ("sctp", "events") => Some(crate::sctp_sys::SCTP_EVENTS),
            ("sctp", "get_assoc_stats") => Some(crate::sctp_sys::SCTP_GET_ASSOC_STATS),
            ("sctp", "get_peer_addr_info") => Some(crate::sctp_sys::SCTP_GET_PEER_ADDR_INFO),
            ("sctp", "initmsg") => Some(crate::sctp_sys::SCTP_INITMSG),
            ("sctp", "primary_addr") => Some(crate::sctp_sys::SCTP_PRIMARY_ADDR),
            ("sctp", "rtoinfo") => Some(crate::sctp_sys::SCTP_RTOINFO),
            ("sctp", "set_peer_primary_addr") => Some(crate::sctp_sys::SCTP_SET_PEER_PRIMARY_ADDR),
            ("sctp", "status") => Some(crate::sctp_sys::SCTP_STATUS),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// `prim_socket:init/0` calls this private NIF for each of its five tables.
/// This is a live boot producer: the returned lists are folded by OTP's
/// `protocols_table`, `options_table`, and `merge_values` without a second
/// DREAM-owned copy of the tables.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_supports", arity = 1, cost = 3)]
pub fn bif_ps_nif_supports_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let key = key.as_ref().map(Atom::as_str);
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        match key {
            Some("ioctl_requests") => {
                for (name, code, _) in socket_ioctl::IOCTL_REQUESTS.iter().rev() {
                    list = selected_nif_support_pair(builder, name, *code as i64, list)?;
                }
            }
            Some("ioctl_flags") => {
                for (name, bit) in socket_ioctl::IOCTL_FLAGS.iter().rev() {
                    list = selected_nif_support_pair(builder, name, i64::from(*bit), list)?;
                }
            }
            Some("msg_flags") => {
                for (name, bit) in MSG_FLAG_TABLE.iter().rev() {
                    list = selected_nif_support_pair(builder, name, i64::from(*bit), list)?;
                }
            }
            Some("protocols") => {
                for (names, number) in host_protocols().iter().rev() {
                    let mut name_list = builder.nil()?;
                    for name in names.iter().rev() {
                        let name = builder
                            .atom(Atom::from_utf8(name.as_bytes()).expect("protocol name"))?;
                        name_list = builder.cons(name, name_list)?;
                    }
                    let number = builder.signed_integer(i64::from(*number))?;
                    let pair = builder.tuple(&[name_list, number])?;
                    list = builder.cons(pair, list)?;
                }
            }
            Some("options") => {
                for (level, plain) in OPTION_LEVELS.iter().rev() {
                    let mut options = builder.nil()?;
                    // The private encoding table includes hosted options even
                    // when OTP's public capability query hides them.
                    let mut names: Vec<_> = plain
                        .iter()
                        .filter(|option| option.hosted)
                        .map(|option| option.name)
                        .collect();
                    if let Some((_, structured)) = STRUCTURED_OPTIONS
                        .iter()
                        .find(|(candidate, _)| candidate == level)
                    {
                        names.extend_from_slice(structured);
                    }
                    if *level == "sctp" {
                        names.extend_from_slice(UNIMPLEMENTED_SCTP_OPTIONS);
                    }
                    names.sort_unstable();
                    for name in names.into_iter().rev() {
                        let name_word = builder.atom(Atom::known(name))?;
                        let option = if let Some(number) = selected_nif_option_number(level, name) {
                            let number = builder.signed_integer(i64::from(number))?;
                            builder.tuple(&[name_word, number])?
                        } else {
                            name_word
                        };
                        options = builder.cons(option, options)?;
                    }
                    let level_number = match *level {
                        "socket" => libc::SOL_SOCKET,
                        "ip" => libc::IPPROTO_IP,
                        "ipv6" => libc::IPPROTO_IPV6,
                        "tcp" => libc::IPPROTO_TCP,
                        "udp" => libc::IPPROTO_UDP,
                        "sctp" => crate::sctp_sys::IPPROTO_SCTP,
                        _ => unreachable!("only hosted option levels are iterated"),
                    };
                    let level = builder.atom(Atom::known(level))?;
                    let number = builder.signed_integer(i64::from(level_number))?;
                    let entry = builder.tuple(&[level, number, options])?;
                    list = builder.cons(entry, list)?;
                }
            }
            _ => {}
        }
        builder.select(list)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// `prim_socket:supports() -> [{Feature, boolean()}]`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 0, cost = 3)]
pub fn bif_ps_supports_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_capability_terminal(
        call,
        args,
        SelectedCapabilityQuery::Features {
            sctp: host_supports_sctp(),
        },
    )
}

/// `prim_socket:supports(Key) -> [{Capability, boolean()}]`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 1, cost = 3)]
pub fn bif_ps_supports_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let query = match key.as_ref().map(Atom::as_str) {
        Some("protocols") => SelectedCapabilityQuery::Protocols(supported_protocols()),
        Some("options") => SelectedCapabilityQuery::Options,
        Some("msg_flags") => SelectedCapabilityQuery::MsgFlags,
        Some("ioctl_requests") => SelectedCapabilityQuery::IoctlRequests,
        Some("ioctl_flags") => SelectedCapabilityQuery::IoctlFlags,
        _ => SelectedCapabilityQuery::Empty,
    };
    selected_capability_terminal(call, args, query)
}

/// `prim_socket:supports(options, Level) -> [{Option, boolean()}]`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 2, cost = 3)]
pub fn bif_ps_supports_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_socket_atom_arg(args, 1) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let query = match (key.as_ref().map(Atom::as_str), level) {
        (Some("options"), Some(level)) => SelectedCapabilityQuery::OptionsLevel(level),
        _ => SelectedCapabilityQuery::Empty,
    };
    selected_capability_terminal(call, args, query)
}

pub(super) fn is_supported_feature(name: &str) -> bool {
    match name {
        "ioctl_requests" | "ioctl_flags" | "options" | "msg_flags" | "protocols" => true,
        "ipv6" | "local" | "sendfile" => true,
        "sctp" => host_supports_sctp(),
        "netns" => false,
        _ => false,
    }
}

pub(super) fn selected_socket_bool_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_bool(args, value).unwrap_or_else(|failure| {
        selected_socket_raise(call, selected_socket_install_failure(failure))
    })
}

/// `prim_socket:is_supported(Key) -> boolean()`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "is_supported", arity = 1, cost = 2)]
pub fn bif_ps_is_supported_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    selected_socket_bool_terminal(
        call,
        args,
        key.as_ref()
            .is_some_and(|key| is_supported_feature(key.as_str())),
    )
}

pub(super) fn is_supported_option_name(level: &str, name: &str) -> bool {
    if level == "sctp" && name == "peer_addr_params" {
        return false;
    }
    find_plain_option(level, name).is_some_and(|opt| opt.advertised)
        || STRUCTURED_OPTIONS
            .iter()
            .find(|(candidate, _)| *candidate == level)
            .is_some_and(|(_, options)| options.contains(&name))
}

/// `prim_socket:is_supported(Key, Capability) -> boolean()`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "is_supported", arity = 2, cost = 2)]
pub fn bif_ps_is_supported_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let supported = match key.as_ref().map(Atom::as_str) {
        Some("protocols") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => supported_protocols()
                .iter()
                .any(|candidate| candidate == name.as_str()),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("options") => match selected_socket_option_arg(args, 1) {
            Ok(Some((level, name))) => is_supported_option_name(level.as_str(), name.as_str()),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("ioctl_requests") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => socket_ioctl::ioctl_request(name.as_str()).is_some(),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("ioctl_flags") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => socket_ioctl::IOCTL_FLAGS
                .iter()
                .any(|(candidate, bit)| *candidate == name.as_str() && *bit != 0),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("msg_flags") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => MSG_FLAG_TABLE
                .iter()
                .any(|(candidate, value)| *candidate == name.as_str() && *value != 0),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        _ => false,
    };
    selected_socket_bool_terminal(call, args, supported)
}

// ---------------------------------------------------------------------------
// prim_socket:info/0,1
// ---------------------------------------------------------------------------

pub(super) fn selected_socket_count<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    count: u64,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match i64::try_from(count) {
        Ok(count) => builder.signed_integer(count),
        Err(_) => builder.bigint(num_bigint::BigInt::from(count)),
    }
}

pub(super) fn selected_global_counters_info<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    counters: &GlobalSocketCounters,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let num_cnt_bits = builder.small(64)?;
    let num_dinet = selected_socket_count(builder, counters.num_dinet)?;
    let num_dinet6 = selected_socket_count(builder, counters.num_dinet6)?;
    let num_dlocal = selected_socket_count(builder, counters.num_dlocal)?;
    let num_pip = selected_socket_count(builder, counters.num_pip)?;
    let num_psctp = selected_socket_count(builder, counters.num_psctp)?;
    let num_ptcp = selected_socket_count(builder, counters.num_ptcp)?;
    let num_pudp = selected_socket_count(builder, counters.num_pudp)?;
    let num_sockets = selected_socket_count(builder, counters.num_sockets)?;
    let num_tdgrams = selected_socket_count(builder, counters.num_tdgrams)?;
    let num_tseqpkgs = selected_socket_count(builder, counters.num_tseqpkgs)?;
    let num_tstreams = selected_socket_count(builder, counters.num_tstreams)?;
    builder.ordered_atom_map(&[
        (Atom::known("num_cnt_bits"), num_cnt_bits),
        (Atom::known("num_dinet"), num_dinet),
        (Atom::known("num_dinet6"), num_dinet6),
        (Atom::known("num_dlocal"), num_dlocal),
        (Atom::known("num_pip"), num_pip),
        (Atom::known("num_psctp"), num_psctp),
        (Atom::known("num_ptcp"), num_ptcp),
        (Atom::known("num_pudp"), num_pudp),
        (Atom::known("num_sockets"), num_sockets),
        (Atom::known("num_tdgrams"), num_tdgrams),
        (Atom::known("num_tseqpkgs"), num_tseqpkgs),
        (Atom::known("num_tstreams"), num_tstreams),
    ])
}

// OTP retains SELECTED in each descriptor state after readiness cancellation.
// The remaining state bits derive from this same slot's lifecycle and queues.
pub(super) fn selected_info_states(slot: &Slot) -> (u8, u8) {
    let state = slot.state.lock().expect("socket slot poisoned");
    let mut read = u8::from(slot.bound.load(Ordering::Acquire));
    let mut write = 0;
    if (matches!(slot.origin, SocketOrigin::Created) && matches!(&*state, SockState::Listener(_)))
        || slot.listening.load(Ordering::Acquire)
    {
        read |= 2;
    }
    if !slot
        .pending_accept
        .lock()
        .expect("pending accept poisoned")
        .is_empty()
    {
        read |= 4;
    }
    if matches!(&*state, SockState::Connecting(_)) {
        write |= 8;
    }
    if matches!(&*state, SockState::Stream(_))
        || matches!(&*state, SockState::Udp(socket)
            if socket2::SockRef::from(socket.as_ref()).peer_addr().is_ok())
    {
        write |= 16;
    }
    if let SockState::Nonowning {
        connected,
        connecting,
        ..
    } = &*state
    {
        if *connecting {
            write |= 8;
        }
        if *connected {
            write |= 16;
        }
    }
    if slot.read_selected.load(Ordering::Acquire) {
        read |= 32;
    }
    if slot.write_selected.load(Ordering::Acquire) {
        write |= 32;
    }
    if slot.closing.load(Ordering::Acquire) {
        read |= 128;
        write |= 128;
    }
    if matches!(&*state, SockState::Closed) {
        read |= 64;
        write |= 64;
    }
    (read, write)
}

pub(super) fn selected_info_state_list<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bits: u8,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut result = builder.nil()?;
    for (bit, name) in [
        (64, "closed"),
        (128, "closing"),
        (32, "selected"),
        (16, "connected"),
        (8, "connecting"),
        (4, "accepting"),
        (2, "listening"),
        (1, "bound"),
    ] {
        if bits & bit != 0 {
            let value = builder.atom(Atom::known(name))?;
            result = builder.cons(value, result)?;
        }
    }
    Ok(result)
}

/// Inspect one VM-local socket without retaining a resident term.
///
/// OTP's public `prim_socket:info/1` translates the numeric protocol returned
/// by this private leaf. Closed snapshots remain valid until owner cleanup.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_info",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_info_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (domain, typ, protocol, owner, origin, counters, states, readers, writers, acceptors) =
        if let Some(slot) = registry.get(&key) {
            let states = selected_info_states(&slot);
            let counters = slot
                .counters
                .lock()
                .expect("socket counters poisoned")
                .clone();
            let readers = slot
                .pending_recv
                .lock()
                .expect("pending recv poisoned")
                .len()
                + slot
                    .pending_recvfrom
                    .lock()
                    .expect("pending recvfrom poisoned")
                    .len()
                + slot
                    .pending_recvmsg
                    .lock()
                    .expect("pending recvmsg poisoned")
                    .len();
            let writers = slot
                .pending_send
                .lock()
                .expect("pending send poisoned")
                .len();
            let acceptors = slot
                .pending_accept
                .lock()
                .expect("pending accept poisoned")
                .len();
            (
                slot.domain,
                slot.typ,
                slot.protocol,
                slot.owner(),
                slot.origin,
                counters,
                states,
                readers,
                writers,
                acceptors,
            )
        } else if let Some(closed) = registry.closed_info(&key) {
            (
                closed.domain,
                closed.typ,
                closed.protocol,
                None,
                closed.origin,
                closed.counters,
                (closed.read_state, closed.write_state),
                0,
                0,
                0,
            )
        } else {
            return selected_socket_raise(call, ExceptionSpec::Badarg);
        };
    call.return_built(args, &[], move |builder| {
        let mut count_pairs = Vec::new();
        count_pairs
            .try_reserve_exact(if counters.sendfile.is_some() { 24 } else { 16 })
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (name, count) in [
            ("acc_fails", counters.acc_fails),
            ("acc_success", counters.acc_success),
            ("acc_tries", counters.acc_tries),
            ("acc_waits", counters.acc_waits),
            ("read_byte", counters.read_byte),
            ("read_fails", counters.read_fails),
            ("read_pkg", counters.read_pkg),
            ("read_pkg_max", counters.read_pkg_max),
            ("read_tries", counters.read_tries),
            ("read_waits", counters.read_waits),
            ("write_byte", counters.write_byte),
            ("write_fails", counters.write_fails),
            ("write_pkg", counters.write_pkg),
            ("write_pkg_max", counters.write_pkg_max),
            ("write_tries", counters.write_tries),
            ("write_waits", counters.write_waits),
        ] {
            count_pairs.push((Atom::known(name), selected_socket_count(builder, count)?));
        }
        if let Some(sendfile) = &counters.sendfile {
            for (name, count) in [
                ("sendfile", sendfile.cnt),
                ("sendfile_byte", sendfile.byte),
                ("sendfile_fails", sendfile.fails),
                ("sendfile_max", sendfile.max),
                ("sendfile_pkg", sendfile.pkg),
                ("sendfile_pkg_max", sendfile.pkg_max),
                ("sendfile_tries", sendfile.tries),
                ("sendfile_waits", sendfile.waits),
            ] {
                count_pairs.push((Atom::known(name), selected_socket_count(builder, count)?));
            }
        }
        let counters = builder.ordered_atom_map(&count_pairs)?;
        let ctype = match origin {
            SocketOrigin::Created => builder.atom(Atom::known("normal"))?,
            SocketOrigin::Adopted(_) => builder.atom(Atom::known("fromfd"))?,
            SocketOrigin::Duplicated(fd) => {
                let tag = builder.atom(Atom::known("fromfd"))?;
                let fd = builder.signed_integer(i64::from(fd))?;
                builder.tuple(&[tag, fd])?
            }
        };
        let domain = builder.atom(Atom::known(match domain {
            SockDomain::Inet => "inet",
            SockDomain::Inet6 => "inet6",
            SockDomain::Local => "local",
        }))?;
        let typ = builder.atom(Atom::known(typ.name()))?;
        let protocol = builder.signed_integer(i64::from(protocol))?;
        let owner = match owner {
            Some(owner) => builder.pid(owner)?,
            None => builder.atom(Atom::known("undefined"))?,
        };
        let rstates = selected_info_state_list(builder, states.0)?;
        let wstates = selected_info_state_list(builder, states.1)?;
        let readers = selected_socket_count(builder, readers as u64)?;
        let writers = selected_socket_count(builder, writers as u64)?;
        let acceptors = selected_socket_count(builder, acceptors as u64)?;
        let info = builder.ordered_atom_map(&[
            (Atom::known("counters"), counters),
            (Atom::known("ctype"), ctype),
            (Atom::known("domain"), domain),
            (Atom::known("num_acceptors"), acceptors),
            (Atom::known("num_readers"), readers),
            (Atom::known("num_writers"), writers),
            (Atom::known("owner"), owner),
            (Atom::known("protocol"), protocol),
            (Atom::known("rstates"), rstates),
            (Atom::known("type"), typ),
            (Atom::known("wstates"), wstates),
        ])?;
        builder.select(info)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Set the default registry participation for sockets subsequently opened in
/// this VM. Existing sockets retain their descriptor-local setting.
///
/// OTP: `prim_socket.erl::use_registry/1` and
/// `prim_socket_nif.c::esock_command_use_socket_registry`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "use_registry", arity = 1, cost = 3)]
pub fn bif_ps_use_registry_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let enabled = match selected_socket_atom_arg(args, 0) {
        Ok(Some(value)) if value.as_str() == "true" => true,
        Ok(Some(value)) if value.as_str() == "false" => false,
        Ok(_) => {
            return match args.with_term_ref(0, |value| call.raise_socket_invalid_data(value)) {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(failure)) => {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }
                Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    registry
        .default_use_registry
        .store(enabled, Ordering::Release);
    outcome
}

pub(super) fn host_iov_max() -> i64 {
    nix::unistd::sysconf(nix::unistd::SysconfVar::IOV_MAX)
        .ok()
        .flatten()
        .filter(|limit| *limit >= 0)
        .unwrap_or(0)
}

/// `prim_socket:info() -> info()`
///
/// Report OTP's global host-information shape and a consistent snapshot of
/// the current VM's live modern sockets. The registry toggle is the per-VM
/// default used by subsequent opens. DREAM does not expose extended-error
/// payloads or use separate I/O worker threads, so those implementation
/// toggles are truthfully `false`. The I/O backend name identifies the Tokio
/// reactor used by this host.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `info/0` and
/// `erts/emulator/nifs/common/prim_socket_nif.c` `esock_global_info`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "info", arity = 0, cost = 5)]
pub fn bif_ps_info_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let counters = registry.global_counters();
    let use_registry = registry.default_use_registry.load(Ordering::Acquire);
    let iov_max = host_iov_max();
    call.return_built(args, &[], move |builder| {
        let counters = selected_global_counters_info(builder, &counters)?;
        let name = builder.atom(Atom::known("tokio"))?;
        // This is the linked libsctp helper capability, not socket(sctp).
        let sctp = builder.atom(Atom::known("undefined"))?;
        let io_backend = builder
            .ordered_atom_map(&[(Atom::known("name"), name), (Atom::known("sctp"), sctp)])?;
        let false_atom = builder.atom(Atom::known("false"))?;
        let use_registry =
            builder.atom(Atom::known(if use_registry { "true" } else { "false" }))?;
        let iov_max = builder.signed_integer(iov_max)?;
        let info = builder.ordered_atom_map(&[
            (Atom::known("counters"), counters),
            (Atom::known("debug"), false_atom),
            (Atom::known("eei"), false_atom),
            (Atom::known("io_backend"), io_backend),
            (Atom::known("iov_max"), iov_max),
            (Atom::known("iow"), false_atom),
            (Atom::known("socket_debug"), false_atom),
            (Atom::known("use_registry"), use_registry),
        ])?;
        builder.select(info)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(test)]
mod protocol_order_tests {
    use super::*;

    #[test]
    fn missing_database_keeps_builtin_protocol_numbers() {
        let table = protocol_table("", protocol_defaults());
        for (name, number) in [
            ("ip", 0),
            ("ipv6", 41),
            ("tcp", 6),
            ("udp", 17),
            ("igmp", 2),
        ] {
            assert!(
                table
                    .iter()
                    .any(|(names, actual)| names == &[name] && *actual == number)
            );
        }
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "hurd"))]
        assert_eq!(table.first(), Some(&(vec!["mptcp".to_owned()], 262)));
    }

    #[test]
    fn defaults_and_duplicate_host_aliases_keep_otp_merge_order() {
        let table = protocol_table(
            "first 7 a b\nsecond 7 c d\n",
            [("default", 7), ("other", 9)],
        );
        assert_eq!(
            table,
            vec![
                (vec!["other".to_owned()], 9),
                (vec!["default".to_owned()], 7),
                (vec!["second".to_owned(), "d".to_owned(), "c".to_owned()], 7),
                (vec!["first".to_owned(), "b".to_owned(), "a".to_owned()], 7),
            ]
        );
    }
}
