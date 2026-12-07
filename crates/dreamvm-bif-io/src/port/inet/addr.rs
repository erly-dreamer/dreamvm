//! Socket address codecs: `prim_inet`'s request encoding (`inet_set_faddress`) and
//! the driver's reply encoding (`inet_get_address`).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use rustix::net::{AddressFamily, SocketAddrAny, SocketAddrUnix};

use super::term::Term;

/// `sizeof(sun_path)`.
const SUN_PATH_LEN: usize = 108;

/// Whether a `struct sockaddr` starts with its own length (`sa_len`).
const SA_HAS_LEN: bool = cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
));

/// The address families `prim_inet` names (`INET_AF_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Inet,
    Inet6,
    Local,
}

impl Family {
    pub(crate) fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Inet),
            2 => Some(Self::Inet6),
            5 => Some(Self::Local),
            _ => None,
        }
    }

    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Inet => 1,
            Self::Inet6 => 2,
            Self::Local => 5,
        }
    }

    pub(crate) fn os(self) -> AddressFamily {
        match self {
            Self::Inet => AddressFamily::INET,
            Self::Inet6 => AddressFamily::INET6,
            Self::Local => AddressFamily::UNIX,
        }
    }
}

/// A socket address as the driver holds and reports it.
///
/// A local address is the `sun_path` bytes `inet_get_address` reports: a path
/// without its NUL, an abstract name behind its leading NUL, or nothing for an
/// unnamed socket. The kernel may report a path that fills `sun_path` with no
/// NUL at all; rustix's `SocketAddrUnix` cannot read one back, so an address
/// becomes a rustix value only on its way into a socket call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Addr {
    Ip(SocketAddr),
    Local(Vec<u8>),
}

impl Addr {
    /// The address for `bind`, `connect` or `sendto`; `None` for a local path
    /// that the current target cannot represent (for example an embedded NUL,
    /// or an abstract name outside Linux/Android).
    pub(crate) fn os(&self) -> Option<SocketAddrAny> {
        match self {
            Self::Ip(addr) => Some((*addr).into()),
            Self::Local(path) => {
                let unix = match path.split_first() {
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    None => SocketAddrUnix::new_unnamed(),
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    Some((0, name)) => SocketAddrUnix::new_abstract_name(name).ok()?,
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    Some((0, _)) => return None,
                    _ => SocketAddrUnix::new(path.as_slice()).ok()?,
                };
                Some(unix.into())
            }
        }
    }

    pub(crate) fn family(&self) -> Family {
        match self {
            Self::Ip(SocketAddr::V4(_)) => Family::Inet,
            Self::Ip(SocketAddr::V6(_)) => Family::Inet6,
            Self::Local(_) => Family::Local,
        }
    }

    /// The IP port; a local address has none.
    pub(crate) fn port(&self) -> u16 {
        match self {
            Self::Ip(addr) => addr.port(),
            Self::Local(_) => 0,
        }
    }
}

/// Decodes one tagged address and returns it with the bytes it used. `ANY` and
/// `LOOPBACK` take the family of the socket, as the driver's `sfamily` does.
pub(crate) fn decode(
    socket_family: Option<Family>,
    buf: &[u8],
) -> Result<(Addr, usize), &'static str> {
    let (&tag, rest) = buf.split_first().ok_or("einval")?;
    let port = |rest: &[u8]| -> Result<u16, &'static str> {
        rest.first_chunk::<2>()
            .map(|p| u16::from_be_bytes(*p))
            .ok_or("einval")
    };
    match tag {
        1 => {
            let a = rest.get(2..6).ok_or("einval")?;
            let ip = Ipv4Addr::new(a[0], a[1], a[2], a[3]);
            Ok((Addr::Ip(SocketAddrV4::new(ip, port(rest)?).into()), 7))
        }
        2 => {
            let a: [u8; 16] = rest
                .get(2..18)
                .and_then(|a| a.try_into().ok())
                .ok_or("einval")?;
            // The flow info and scope id are optional; only a complete word is
            // read, and only a complete word counts as used.
            let word = |i: usize| {
                rest.get(i..i + 4)
                    .map(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]))
            };
            let (flow, scope) = (word(18), word(22));
            let addr = SocketAddrV6::new(
                Ipv6Addr::from(a),
                port(rest)?,
                flow.unwrap_or(0),
                scope.unwrap_or(0),
            );
            let used = 19 + 4 * usize::from(flow.is_some()) + 4 * usize::from(scope.is_some());
            Ok((Addr::Ip(addr.into()), used))
        }
        3 | 4 => {
            let p = port(rest)?;
            let any = tag == 3;
            let ip = match socket_family {
                Some(Family::Inet) if any => Ipv4Addr::UNSPECIFIED.into(),
                Some(Family::Inet) => Ipv4Addr::LOCALHOST.into(),
                Some(Family::Inet6) if any => Ipv6Addr::UNSPECIFIED.into(),
                Some(Family::Inet6) => Ipv6Addr::LOCALHOST.into(),
                // `inet_set_address` answers a socket of any other family `einval`.
                _ => return Err("einval"),
            };
            Ok((Addr::Ip(SocketAddr::new(ip, p)), 3))
        }
        5 => {
            let (&len, path) = rest.split_first().ok_or("einval")?;
            let path = path.get(..usize::from(len)).ok_or("einval")?;
            // A path needs one byte of `sun_path` for its NUL; a Linux/Android
            // abstract name does not.
            let is_abstract =
                cfg!(any(target_os = "linux", target_os = "android")) && path.first() == Some(&0);
            if path.len() + usize::from(!is_abstract) > SUN_PATH_LEN {
                return Err("einval");
            }
            // An empty path is the bare family, which `bind` autobinds.
            let addr = Addr::Local(path.to_vec());
            addr.os().ok_or("einval")?;
            Ok((addr, 2 + usize::from(len)))
        }
        _ => Err("eafnosupport"),
    }
}

/// The address as the driver replies it. `None` for a local address too long
/// for its length byte.
pub(crate) fn encode(addr: &Addr, out: &mut Vec<u8>) -> Option<()> {
    match addr {
        Addr::Ip(SocketAddr::V4(a)) => {
            out.push(1);
            out.extend_from_slice(&a.port().to_be_bytes());
            out.extend_from_slice(&a.ip().octets());
        }
        Addr::Ip(SocketAddr::V6(a)) => {
            out.push(2);
            out.extend_from_slice(&a.port().to_be_bytes());
            out.extend_from_slice(&a.ip().octets());
        }
        Addr::Local(path) => {
            out.push(5);
            out.push(u8::try_from(path.len()).ok()?);
            out.extend_from_slice(path);
        }
    }
    Some(())
}

/// The family of a `struct sockaddr`. BSD hosts have the structure's length in
/// the first byte and the family in the second.
fn sa_family(bytes: &[u8]) -> Option<i32> {
    let head = *bytes.first_chunk::<2>()?;
    Some(if SA_HAS_LEN {
        i32::from(head[1])
    } else {
        i32::from(u16::from_ne_bytes(head))
    })
}

/// A `struct sockaddr` as the kernel reported it, cut to its reported length,
/// or `None` for a family the drivers do not speak.
pub(crate) fn from_sockaddr(bytes: &[u8]) -> Option<Addr> {
    let port = || bytes.get(2..4).map(|p| u16::from_be_bytes([p[0], p[1]]));
    match sa_family(bytes)? {
        libc::AF_INET => {
            let ip: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
            Some(Addr::Ip(
                SocketAddrV4::new(Ipv4Addr::from(ip), port()?).into(),
            ))
        }
        libc::AF_INET6 => {
            let flow = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
            let ip: [u8; 16] = bytes.get(8..24)?.try_into().ok()?;
            let scope = u32::from_ne_bytes(bytes.get(24..28)?.try_into().ok()?);
            let addr = SocketAddrV6::new(Ipv6Addr::from(ip), port()?, flow, scope);
            Some(Addr::Ip(addr.into()))
        }
        libc::AF_UNIX => {
            // `inet_get_address`: the path runs to its first NUL within the
            // reported length, so a path that fills `sun_path` keeps all of
            // it. A leading NUL is Linux's abstract name, which keeps every
            // reported byte.
            let path = &bytes[2..];
            let end = path.iter().position(|&b| b == 0).filter(|&n| n > 0);
            Some(Addr::Local(path[..end.unwrap_or(path.len())].to_vec()))
        }
        _ => None,
    }
}

/// `{IP, Port}` as message terms: a 4- or 8-tuple, or `{local, Path}` with port 0.
pub(crate) fn terms(addr: &Addr, local_atom: u32) -> (Term, Term) {
    match addr {
        Addr::Ip(SocketAddr::V4(a)) => {
            let ip = a
                .ip()
                .octets()
                .iter()
                .map(|&b| Term::Int(i64::from(b)))
                .collect();
            (Term::Tuple(ip), Term::Int(i64::from(a.port())))
        }
        Addr::Ip(SocketAddr::V6(a)) => {
            let ip = a
                .ip()
                .segments()
                .iter()
                .map(|&s| Term::Int(i64::from(s)))
                .collect();
            (Term::Tuple(ip), Term::Int(i64::from(a.port())))
        }
        Addr::Local(path) => (
            Term::Tuple(vec![Term::Atom(local_atom), Term::Bin(path.clone())]),
            Term::Int(0),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_inet_and_inet6() {
        let (v4, used) = decode(None, &[1, 0x1f, 0x90, 127, 0, 0, 1]).unwrap();
        assert_eq!(used, 7);
        let mut out = Vec::new();
        encode(&v4, &mut out).unwrap();
        assert_eq!(out, [1, 0x1f, 0x90, 127, 0, 0, 1]);

        let mut req = vec![2, 0, 80];
        req.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        req.extend_from_slice(&[0; 8]);
        let (v6, _) = decode(None, &req).unwrap();
        out.clear();
        encode(&v6, &mut out).unwrap();
        assert_eq!(out, req[..19]);
    }

    fn encoded(addr: &Addr) -> Vec<u8> {
        let mut out = Vec::new();
        encode(addr, &mut out).expect("an address prim_inet names");
        out
    }

    #[test]
    fn local_paths_abstract_names_and_the_unnamed_address_round_trip() {
        for request in [
            &b"\x05\x04/tmp"[..],
            #[cfg(any(target_os = "linux", target_os = "android"))]
            b"\x05\x00",
        ] {
            let (addr, used) = decode(Some(Family::Local), request).unwrap();
            assert_eq!(used, request.len());
            assert_eq!(encoded(&addr), request);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let request = b"\x05\x03\x00ab";
            let (abstract_name, used) = decode(Some(Family::Local), request).unwrap();
            assert_eq!(used, request.len());
            assert_eq!(encoded(&abstract_name), request);
            let unix = SocketAddrUnix::try_from(abstract_name.os().unwrap()).unwrap();
            assert_eq!(unix.abstract_name(), Some(&b"ab"[..]));
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        assert_eq!(
            decode(Some(Family::Local), b"\x05\x03\x00ab").unwrap_err(),
            "einval"
        );
        // rustix cannot carry a path with a NUL inside it.
        assert_eq!(decode(None, b"\x05\x03a\x00b").unwrap_err(), "einval");
    }

    #[test]
    fn a_local_path_must_leave_room_for_its_nul() {
        let request = |path: &[u8]| [&[5, path.len() as u8][..], path].concat();
        let longest = [b'a'; SUN_PATH_LEN - 1];
        let (addr, _) = decode(None, &request(&longest)).unwrap();
        assert_eq!(encoded(&addr), request(&longest));
        assert_eq!(
            decode(None, &request(&[b'a'; SUN_PATH_LEN])).unwrap_err(),
            "einval"
        );
        // An abstract name may fill it on Linux/Android.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let mut name = [b'b'; SUN_PATH_LEN];
            name[0] = 0;
            let (addr, _) = decode(None, &request(&name)).unwrap();
            assert_eq!(encoded(&addr), request(&name));
            let mut name = [b'b'; SUN_PATH_LEN + 1];
            name[0] = 0;
            assert_eq!(decode(None, &request(&name)).unwrap_err(), "einval");
        }
        // The length byte promises more than the request holds.
        assert_eq!(decode(None, b"\x05\x04/tm").unwrap_err(), "einval");
        assert_eq!(decode(None, b"\x05").unwrap_err(), "einval");
    }

    #[test]
    fn inet6_carries_flow_info_and_scope_id() {
        let mut req = vec![2, 0, 80];
        req.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        req.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 2]);
        let (addr, used) = decode(None, &req).unwrap();
        assert_eq!(used, 27);
        let Addr::Ip(SocketAddr::V6(v6)) = addr else {
            panic!("an IPv6 address: {addr:?}");
        };
        assert_eq!((v6.port(), v6.flowinfo(), v6.scope_id()), (80, 1, 2));
        // Both words may be missing.
        let (addr, _) = decode(None, &req[..19]).unwrap();
        let Addr::Ip(SocketAddr::V6(v6)) = addr else {
            panic!("an IPv6 address: {addr:?}");
        };
        assert_eq!(v6.scope_id(), 0);
        // A word cut short is not read and not counted as used.
        for (len, used) in [(19, 19), (21, 19), (23, 23), (25, 23), (27, 27)] {
            assert_eq!(decode(None, &req[..len]).unwrap().1, used, "{len} bytes");
        }
        assert_eq!(decode(None, &req[..18]).unwrap_err(), "einval");
    }

    #[test]
    fn loopback_takes_the_socket_family() {
        let (v4, used) = decode(Some(Family::Inet), &[4, 0, 7]).unwrap();
        assert_eq!(used, 3);
        assert_eq!(encoded(&v4), [1, 0, 7, 127, 0, 0, 1]);
        let (v6, _) = decode(Some(Family::Inet6), &[4, 0, 7]).unwrap();
        let mut reply = vec![2, 0, 7];
        reply.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        assert_eq!(encoded(&v6), reply);
        assert_eq!(
            decode(Some(Family::Local), &[4, 0, 7]).unwrap_err(),
            "einval"
        );
    }

    /// A kernel `sockaddr` of `family` followed by `rest`.
    fn sockaddr(family: i32, rest: &[u8]) -> Vec<u8> {
        let head = if SA_HAS_LEN {
            [2 + rest.len() as u8, family as u8]
        } else {
            (family as u16).to_ne_bytes()
        };
        [&head[..], rest].concat()
    }

    #[test]
    fn kernel_addresses_decode_by_family() {
        let v4 = from_sockaddr(&sockaddr(libc::AF_INET, &[0, 80, 10, 0, 0, 1, 0, 0])).unwrap();
        assert_eq!(encoded(&v4), [1, 0, 80, 10, 0, 0, 1]);

        let mut rest = vec![0x1f, 0x90, 0, 0, 0, 5];
        rest.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        rest.extend_from_slice(&3u32.to_ne_bytes());
        let v6 = from_sockaddr(&sockaddr(libc::AF_INET6, &rest)).unwrap();
        let Addr::Ip(SocketAddr::V6(v6)) = v6 else {
            panic!("an IPv6 address: {v6:?}");
        };
        assert_eq!((v6.port(), v6.flowinfo(), v6.scope_id()), (8080, 5, 3));

        // A path ends at its first NUL; an abstract name keeps every byte.
        {
            let path = from_sockaddr(&sockaddr(libc::AF_UNIX, b"/s\0\0")).unwrap();
            assert_eq!(encoded(&path), b"\x05\x02/s");
            let name = from_sockaddr(&sockaddr(libc::AF_UNIX, b"\0a\0b")).unwrap();
            assert_eq!(encoded(&name), b"\x05\x04\0a\0b");
            let unnamed = from_sockaddr(&sockaddr(libc::AF_UNIX, b"")).unwrap();
            assert_eq!(encoded(&unnamed), b"\x05\x00");

            // A path that fills `sun_path` has no NUL of its own. Linux reports it
            // with the NUL it stores one byte past `sun_path`; either way all 108
            // bytes are the path, as `inet_get_address` reports them.
            let full = [b'p'; SUN_PATH_LEN];
            let reply = [&[5, SUN_PATH_LEN as u8][..], &full].concat();
            for reported in [[&full[..], b"\0"].concat(), full.to_vec()] {
                let path = from_sockaddr(&sockaddr(libc::AF_UNIX, &reported)).unwrap();
                assert_eq!(path, Addr::Local(full.to_vec()));
                assert_eq!(encoded(&path), reply);
            }
        }

        assert!(from_sockaddr(&sockaddr(libc::AF_INET, &[0, 80, 10])).is_none());
        #[cfg(target_os = "linux")]
        assert!(from_sockaddr(&sockaddr(libc::AF_PACKET, &[0; 12])).is_none());
        assert!(from_sockaddr(&sockaddr(0x7fff, &[0; 12])).is_none());
        assert!(from_sockaddr(&[2]).is_none());
    }

    #[test]
    fn message_terms_name_a_local_address_with_port_zero() {
        let local_atom = 42;
        let (v4, _) = decode(None, &[1, 0, 9, 1, 2, 3, 4]).unwrap();
        let ip = (1..=4).map(Term::Int).collect();
        assert_eq!(terms(&v4, local_atom), (Term::Tuple(ip), Term::Int(9)));
        let (path, _) = decode(None, b"\x05\x02/s").unwrap();
        assert_eq!(
            terms(&path, local_atom),
            (
                Term::Tuple(vec![Term::Atom(local_atom), Term::Bin(b"/s".to_vec())]),
                Term::Int(0)
            )
        );
    }

    #[test]
    fn any_takes_the_socket_family() {
        assert_eq!(decode(None, &[3, 0, 0]).unwrap_err(), "einval");
        assert_eq!(
            decode(Some(Family::Local), &[3, 0, 0]).unwrap_err(),
            "einval"
        );
        let (any, _) = decode(Some(Family::Inet6), &[3, 0, 9]).unwrap();
        assert_eq!(any, Addr::Ip((Ipv6Addr::UNSPECIFIED, 9).into()));
        assert_eq!(decode(None, &[1, 0, 0, 1]).unwrap_err(), "einval");
        assert_eq!(decode(None, &[9, 0, 0]).unwrap_err(), "eafnosupport");
    }
}
