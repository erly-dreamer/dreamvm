//! `prim_socket` protocol and option-number capability metadata.

use std::sync::OnceLock;

use crate::net::sctp_sys::IPPROTO_SCTP;

/// One protocol-database entry: the name followed by its aliases, and the
/// protocol number.
pub(crate) type ProtocolEntry = (Vec<String>, i32);

/// Whether this host can create an SCTP socket.
///
/// An answer that says the host lacks SCTP (`EPROTONOSUPPORT` and the like) is
/// remembered for the process. Any other failure, descriptor exhaustion or a
/// permission refusal that may be lifted, answers `false` for this call only,
/// so a later call can observe the real capability.
pub(crate) fn host_supports_sctp_for_core() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    sctp_support(&SUPPORTED, || {
        socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::SEQPACKET,
            Some(socket2::Protocol::from(IPPROTO_SCTP)),
        )
        .map(drop)
    })
}

fn sctp_support(cache: &OnceLock<bool>, probe: impl FnOnce() -> std::io::Result<()>) -> bool {
    if let Some(known) = cache.get() {
        return *known;
    }
    match probe() {
        Ok(()) => *cache.get_or_init(|| true),
        Err(error) if sctp_is_unavailable(&error) => *cache.get_or_init(|| false),
        Err(_) => false,
    }
}

/// Whether a failed SCTP socket creation means this host will never offer it.
fn sctp_is_unavailable(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EPROTONOSUPPORT | libc::ESOCKTNOSUPPORT | libc::EAFNOSUPPORT | libc::EPROTOTYPE)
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

#[cfg(test)]
mod protocol_order_tests {
    use super::*;
    use crate::net::socket_nif::option_tables::find_option_number;

    #[test]
    fn only_a_definite_refusal_makes_sctp_unavailable() {
        for errno in [libc::EPROTONOSUPPORT, libc::ESOCKTNOSUPPORT] {
            assert!(sctp_is_unavailable(&std::io::Error::from_raw_os_error(
                errno
            )));
        }
        for errno in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOMEM,
            libc::EACCES,
            libc::EPERM,
        ] {
            assert!(!sctp_is_unavailable(&std::io::Error::from_raw_os_error(
                errno
            )));
        }
    }

    #[test]
    fn unimplemented_structured_sctp_options_are_not_advertised_as_supported() {
        assert_eq!(find_option_number("sctp", "rtoinfo"), None);
        assert_eq!(find_option_number("sctp", "status"), None);
        assert_eq!(
            find_option_number("sctp", "nodelay"),
            Some(crate::net::sctp_sys::SCTP_NODELAY)
        );
    }

    #[test]
    fn a_transient_probe_failure_is_not_remembered() {
        let cache = OnceLock::new();
        let failing = || Err(std::io::Error::from_raw_os_error(libc::EMFILE));
        assert!(!sctp_support(&cache, failing));
        assert!(cache.get().is_none());
        assert!(sctp_support(&cache, || Ok(())), "a later probe is made");
        assert!(sctp_support(&cache, failing), "success is remembered");
    }

    #[test]
    fn a_definite_refusal_is_remembered() {
        let cache = OnceLock::new();
        let refused = || Err(std::io::Error::from_raw_os_error(libc::EPROTONOSUPPORT));
        assert!(!sctp_support(&cache, refused));
        assert!(!sctp_support(&cache, || Ok(())));
    }

    #[test]
    fn the_protocol_table_lists_sctp_whatever_the_host_probe_said() {
        let table = protocol_table("", protocol_defaults());
        assert!(
            table
                .iter()
                .any(|(names, number)| names == &["sctp"] && *number == 132)
        );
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
