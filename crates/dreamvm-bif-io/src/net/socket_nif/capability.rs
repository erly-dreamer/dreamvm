//! `prim_socket` protocol and option-number capability metadata.

use std::sync::OnceLock;

use super::option_tables::find_plain_option;
use crate::net::sctp_sys::IPPROTO_SCTP;

/// One protocol-database entry: the name followed by its aliases, and the
/// protocol number.
pub(crate) type ProtocolEntry = (Vec<String>, i32);

/// Whether this host can create an SCTP socket.
///
/// A refusal that says the host lacks SCTP is remembered. A transient failure
/// such as descriptor exhaustion answers `false` for this call only, so a later
/// call can observe the real capability.
pub(crate) fn host_supports_sctp_for_core() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    if let Some(known) = SUPPORTED.get() {
        return *known;
    }
    let probe = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::SEQPACKET,
        Some(socket2::Protocol::from(IPPROTO_SCTP)),
    );
    match probe {
        Ok(_) => *SUPPORTED.get_or_init(|| true),
        Err(error) if sctp_is_unavailable(&error) => *SUPPORTED.get_or_init(|| false),
        Err(_) => false,
    }
}

/// Whether a failed SCTP socket creation means this host will never offer it.
fn sctp_is_unavailable(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::EPROTONOSUPPORT
                | libc::ESOCKTNOSUPPORT
                | libc::EAFNOSUPPORT
                | libc::EPROTOTYPE
                | libc::EACCES
                | libc::EPERM
        )
    )
}

/// Protocols the host knows, as OTP's `esock_supports_protocols` reports them.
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
    .filter(|(name, _)| *name != "sctp" || host_supports_sctp_for_core())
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
    entries.reverse();
    for (name, number) in defaults {
        entries.insert(0, (vec![name.to_owned()], number));
    }
    entries
}

pub(crate) fn selected_nif_option_number(level: &str, name: &str) -> Option<i32> {
    if let Some(option) = find_plain_option(level, name) {
        return Some(option.sys_opt);
    }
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
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
mod protocol_order_tests {
    use super::*;

    #[test]
    fn structured_sctp_options_are_listed_without_a_number() {
        assert_eq!(selected_nif_option_number("sctp", "initmsg"), None);
        assert_eq!(selected_nif_option_number("sctp", "status"), None);
        assert!(selected_nif_option_number("sctp", "nodelay").is_some());
    }

    #[test]
    fn only_a_definite_refusal_makes_sctp_unavailable() {
        for errno in [libc::EPROTONOSUPPORT, libc::ESOCKTNOSUPPORT, libc::EACCES] {
            assert!(sctp_is_unavailable(&std::io::Error::from_raw_os_error(
                errno
            )));
        }
        for errno in [libc::EMFILE, libc::ENFILE, libc::ENOMEM, libc::ENOBUFS] {
            assert!(!sctp_is_unavailable(&std::io::Error::from_raw_os_error(
                errno
            )));
        }
    }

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
