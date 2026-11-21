//! Socket address codecs: `prim_inet`'s request encoding (`inet_set_faddress`) and
//! the driver's reply encoding (`inet_get_address`).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

use rustix::net::{AddressFamily, SocketAddrAny, SocketAddrUnix};

use super::term::Term;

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

/// Decodes one tagged address and returns it with the bytes it used. `ANY` and
/// `LOOPBACK` take the family of the socket, as the driver's `sfamily` does.
pub(crate) fn decode(
    socket_family: Option<Family>,
    buf: &[u8],
) -> Result<(SocketAddrAny, usize), &'static str> {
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
            Ok((SocketAddrV4::new(ip, port(rest)?).into(), 7))
        }
        2 => {
            let a: [u8; 16] = rest
                .get(2..18)
                .and_then(|a| a.try_into().ok())
                .ok_or("einval")?;
            let word = |i: usize| {
                rest.get(i..i + 4)
                    .map_or(0, |w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]))
            };
            let addr = SocketAddrV6::new(Ipv6Addr::from(a), port(rest)?, word(18), word(22));
            Ok((addr.into(), buf.len().min(27)))
        }
        3 | 4 => {
            let p = port(rest)?;
            let any = tag == 3;
            let addr: SocketAddrAny = match socket_family {
                Some(Family::Inet) => {
                    let ip = if any {
                        Ipv4Addr::UNSPECIFIED
                    } else {
                        Ipv4Addr::LOCALHOST
                    };
                    SocketAddrV4::new(ip, p).into()
                }
                Some(Family::Inet6) => {
                    let ip = if any {
                        Ipv6Addr::UNSPECIFIED
                    } else {
                        Ipv6Addr::LOCALHOST
                    };
                    SocketAddrV6::new(ip, p, 0, 0).into()
                }
                _ => return Err("eafnosupport"),
            };
            Ok((addr, 3))
        }
        5 => {
            let (&len, path) = rest.split_first().ok_or("einval")?;
            let path = path.get(..usize::from(len)).ok_or("einval")?;
            // An empty path is the bare family, which `bind` autobinds.
            let addr = match path.split_first() {
                None => Ok(SocketAddrUnix::new_unnamed()),
                Some((0, name)) => SocketAddrUnix::new_abstract_name(name),
                Some(_) => SocketAddrUnix::new(path),
            }
            .map_err(|_| "einval")?;
            Ok((addr.into(), 2 + usize::from(len)))
        }
        _ => Err("eafnosupport"),
    }
}

/// The address as the driver replies it. `None` for a family `prim_inet` cannot name.
pub(crate) fn encode(addr: &SocketAddrAny, out: &mut Vec<u8>) -> Option<()> {
    match addr.address_family() {
        AddressFamily::INET => {
            let a = SocketAddrV4::try_from(addr.clone()).ok()?;
            out.push(1);
            out.extend_from_slice(&a.port().to_be_bytes());
            out.extend_from_slice(&a.ip().octets());
        }
        AddressFamily::INET6 => {
            let a = SocketAddrV6::try_from(addr.clone()).ok()?;
            out.push(2);
            out.extend_from_slice(&a.port().to_be_bytes());
            out.extend_from_slice(&a.ip().octets());
        }
        AddressFamily::UNIX => {
            let path = local_path(addr)?;
            out.push(5);
            out.push(u8::try_from(path.len()).ok()?);
            out.extend_from_slice(&path);
        }
        _ => return None,
    }
    Some(())
}

/// A `struct sockaddr` as the kernel reported it (`recvmsg(2)`'s source), or
/// `None` for a family the drivers do not speak.
pub(crate) fn from_sockaddr(bytes: &[u8]) -> Option<SocketAddrAny> {
    let family = i32::from(u16::from_ne_bytes(*bytes.first_chunk::<2>()?));
    let port = || bytes.get(2..4).map(|p| u16::from_be_bytes([p[0], p[1]]));
    match family {
        libc::AF_INET => {
            let ip: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
            Some(SocketAddrV4::new(Ipv4Addr::from(ip), port()?).into())
        }
        libc::AF_INET6 => {
            let flow = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
            let ip: [u8; 16] = bytes.get(8..24)?.try_into().ok()?;
            let scope = u32::from_ne_bytes(bytes.get(24..28)?.try_into().ok()?);
            Some(SocketAddrV6::new(Ipv6Addr::from(ip), port()?, flow, scope).into())
        }
        libc::AF_UNIX => {
            let path = &bytes[2..];
            // A path ends at its first NUL; an abstract name keeps every byte.
            let end = path.iter().position(|&b| b == 0).filter(|&n| n > 0);
            let path = &path[..end.unwrap_or(path.len())];
            let unix = match path.split_first() {
                None => SocketAddrUnix::new_unnamed(),
                Some((0, name)) => SocketAddrUnix::new_abstract_name(name).ok()?,
                Some(_) => SocketAddrUnix::new(path).ok()?,
            };
            Some(unix.into())
        }
        _ => None,
    }
}

fn local_path(addr: &SocketAddrAny) -> Option<Vec<u8>> {
    let unix = SocketAddrUnix::try_from(addr.clone()).ok()?;
    // An unnamed socket (the kernel reports only the family) has an empty path;
    // rustix spells it as an empty abstract name.
    if unix.is_unnamed() || unix.abstract_name() == Some(&[]) {
        return Some(Vec::new());
    }
    if let Some(name) = unix.abstract_name() {
        let mut path = vec![0];
        path.extend_from_slice(name);
        return Some(path);
    }
    Some(unix.path_bytes().map(<[u8]>::to_vec).unwrap_or_default())
}

/// `{IP, Port}` as message terms: a 4- or 8-tuple, or `{local, Path}` with port 0.
pub(crate) fn terms(addr: &SocketAddrAny, local_atom: u32) -> Option<(Term, Term)> {
    match addr.address_family() {
        AddressFamily::INET => {
            let a = SocketAddrV4::try_from(addr.clone()).ok()?;
            let ip = a
                .ip()
                .octets()
                .iter()
                .map(|&b| Term::Int(i64::from(b)))
                .collect();
            Some((Term::Tuple(ip), Term::Int(i64::from(a.port()))))
        }
        AddressFamily::INET6 => {
            let a = SocketAddrV6::try_from(addr.clone()).ok()?;
            let ip = a
                .ip()
                .segments()
                .iter()
                .map(|&s| Term::Int(i64::from(s)))
                .collect();
            Some((Term::Tuple(ip), Term::Int(i64::from(a.port()))))
        }
        AddressFamily::UNIX => {
            let path = local_path(addr)?;
            Some((
                Term::Tuple(vec![Term::Atom(local_atom), Term::Bin(path)]),
                Term::Int(0),
            ))
        }
        _ => None,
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

    #[test]
    fn any_takes_the_socket_family() {
        assert_eq!(decode(None, &[3, 0, 0]).unwrap_err(), "eafnosupport");
        let (any, _) = decode(Some(Family::Inet6), &[3, 0, 9]).unwrap();
        assert_eq!(any.address_family(), AddressFamily::INET6);
        assert_eq!(decode(None, &[1, 0, 0, 1]).unwrap_err(), "einval");
        assert_eq!(decode(None, &[9, 0, 0]).unwrap_err(), "eafnosupport");
    }
}
