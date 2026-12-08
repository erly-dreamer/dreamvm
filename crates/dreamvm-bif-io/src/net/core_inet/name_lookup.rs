//! `prim_net` name lookups: `getaddrinfo` and `getnameinfo`.
//!
//! The host resolver can block on the network, so a lookup never runs on a
//! scheduler thread. The BIF decodes and checks its arguments where it is
//! called, then a dirty I/O worker calls the resolver and builds the reply,
//! and the calling process waits for it without holding its scheduler.

use dreamvm_core_bif::BIF_RAW;
use std::ffi::CString;
use std::sync::{Arc, OnceLock};

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_nif::typed_bif::{
    DirtyTypedOutcome, TypedBifOut, TypedDirtyEncodeReturn, TypedDirtySchedule,
    decode_dirty_slab_arg, register_dirty_callsite, run_typed_dirty_bif,
};
use dreamvm_nif::{BeamDecode, Bytes};
use erly_etf::Term;
use erly_symbols::Atom;

use super::*;
use crate::net::net_nif::{
    AddrInfoOwned, NameInfoError, eai_reason, getaddrinfo_blocking, getnameinfo_blocking,
    sockaddr_bytes,
};

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn int(value: i64) -> Term {
    match i32::try_from(value) {
        Ok(n) => Term::Integer(n),
        Err(_) => {
            let mut digits = value.unsigned_abs().to_le_bytes().to_vec();
            while digits.last() == Some(&0) {
                digits.pop();
            }
            let sign = if value < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            };
            Term::BigInt(erly_etf::BigInt { sign, digits })
        }
    }
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn charlist(bytes: &[u8]) -> Term {
    list(bytes.iter().map(|&b| Term::SmallInteger(b)).collect())
}

fn map(pairs: Vec<(&str, Term)>) -> Term {
    Term::Map(pairs.into_iter().map(|(k, v)| (atom(k), v)).collect())
}

fn tagged(tag: &str, value: Term) -> Term {
    Term::Tuple(vec![atom(tag), value])
}

/// The `socket:sockaddr()` map of a resolved address.
pub(super) fn sockaddr_term(addr: &SockAddrOwned) -> Term {
    match addr {
        SockAddrOwned::V4 { port, octets } => map(vec![
            (
                "addr",
                Term::Tuple(octets.iter().map(|&o| int(i64::from(o))).collect()),
            ),
            ("family", atom("inet")),
            ("port", int(i64::from(*port))),
        ]),
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => map(vec![
            (
                "addr",
                Term::Tuple(segs.iter().map(|&s| int(i64::from(s))).collect()),
            ),
            ("family", atom("inet6")),
            ("flowinfo", int(i64::from(*flowinfo))),
            ("port", int(i64::from(*port))),
            ("scope_id", int(i64::from(*scope_id))),
        ]),
        SockAddrOwned::Other => atom("undefined"),
    }
}

/// A dirty worker's call arguments and the tables that decode them.
struct WorkerArgs<'a> {
    slabs: &'a [DetachedTermSlab],
    atoms: &'a Arc<AtomTable>,
    resources: &'a Arc<SharedColdResourceTable>,
}

impl WorkerArgs<'_> {
    fn get<T: for<'b> BeamDecode<'b>>(&self, at: usize) -> Result<T, BifErr> {
        let slab = self.slabs.get(at).ok_or(BifErr::BadArg)?;
        decode_dirty_slab_arg::<T>(slab, self.atoms, self.resources)
    }

    /// Returns `reply` as the call's result.
    fn reply(&self, reply: Result<Term, BifErr>) -> DirtyTypedOutcome {
        match reply {
            Ok(term) => TypedDirtyEncodeReturn::lower_dirty_outcome(
                &TypedBifOut::new(term),
                self.atoms,
                self.resources,
            ),
            Err(e) => DirtyTypedOutcome::Err(e),
        }
    }
}

/// Runs the registered dirty I/O worker `callsite` over `args`, making its
/// reply the result of the current call.
fn on_dirty_io<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    callsite: u64,
    args: &[RawWord],
) -> BifRet<'call> {
    let args: Vec<BifVal<'call>> = args.iter().map(|&w| env.ctx.brand_raw(w)).collect();
    run_typed_dirty_bif(env, &args, callsite)
}

/// OTP `decode_addrinfo_string`: `undefined` passes through, and anything else
/// must be a string (as a binary for the worker).
fn lookup_string(env: &mut CoreBifEnv<'_, '_, '_>, w: RawWord) -> Result<RawWord, BifErr> {
    if atom_eq(env.meta.atoms, w, "undefined") {
        return Ok(w);
    }
    let bytes = latin1_c_string(env.ctx, w, MAX_INET_LIST_ELEMS).ok_or(BifErr::BadArg)?;
    Ok(alloc_binary_raw(&mut env.ctx.heap, &bytes))
}

/// Checks the host and service where the call is made, then resolves them on a
/// dirty I/O worker.
fn getaddrinfo_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    host_w: RawWord,
    service_w: RawWord,
) -> BifRet<'call> {
    static CALLSITE: OnceLock<u64> = OnceLock::new();
    let host = match lookup_string(env, host_w) {
        Ok(host) => host,
        Err(e) => return BifRet::err(e),
    };
    let service = match lookup_string(env, service_w) {
        Ok(service) => service,
        Err(e) => return BifRet::err(e),
    };
    let id =
        *CALLSITE.get_or_init(|| register_dirty_callsite(TypedDirtySchedule::Io, 2, addr_info));
    on_dirty_io(env, id, &[host, service])
}

/// The dirty half of `getaddrinfo`: each argument is a binary or `undefined`.
fn addr_info(
    slabs: &[DetachedTermSlab],
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
) -> DirtyTypedOutcome {
    let args = WorkerArgs {
        slabs,
        atoms,
        resources,
    };
    let string = |at| -> Result<Option<CString>, BifErr> {
        match args.get::<Bytes>(at) {
            Ok(bytes) => CString::new(bytes.as_slice())
                .map(Some)
                .map_err(|_| BifErr::BadArg),
            Err(_) => Ok(None),
        }
    };
    let reply = string(0).and_then(|host| {
        Ok(match getaddrinfo_blocking(host, string(1)?) {
            Ok(nodes) => tagged("ok", list(nodes.iter().map(addr_info_term).collect())),
            Err(rc) => tagged("error", atom(eai_reason(rc))),
        })
    });
    args.reply(reply)
}

/// One address of OTP's `encode_address_info`. The protocol stays a number:
/// `prim_net:getaddrinfo/2` names it from the socket protocol table.
fn addr_info_term(node: &AddrInfoOwned) -> Term {
    let family = domain_name(node.family).map_or(int(i64::from(node.family)), atom);
    let socktype = match node.socktype {
        0 => atom("any"),
        other => type_name(other).map_or(int(i64::from(other)), atom),
    };
    map(vec![
        ("addr", sockaddr_term(&node.addr)),
        ("family", family),
        ("protocol", int(i64::from(node.protocol))),
        ("socktype", socktype),
    ])
}

/// `prim_net:nif_getaddrinfo/3`. As in OTP, the third (hints) argument is
/// reserved and ignored.
pub fn cbif_prim_net_nif_getaddrinfo_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [host_v, serv_v, _hints_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    getaddrinfo_common(env, host_v.raw(BIF_RAW), serv_v.raw(BIF_RAW))
}

/// OTP `decode_nameinfo_flags`: `undefined`, or a list of flag names, read
/// up to the first tail that is not a list cell.
fn decode_nameinfo_flags(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<i32> {
    if atom_eq(env.meta.atoms, w, "undefined") {
        return Some(0);
    }
    if w != RawWord::NIL && env.ctx.as_cons(env.ctx.brand_raw(w)).is_none() {
        return None;
    }
    let mut flags = 0;
    let mut cur = w;
    let mut count = 0usize;
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        if count >= MAX_INET_LIST_ELEMS {
            return None;
        }
        count += 1;
        flags |= match atom_name_owned(env.meta.atoms, hd.raw(BIF_RAW))?.as_str() {
            "namereqd" => libc::NI_NAMEREQD,
            "dgram" => libc::NI_DGRAM,
            "nofqdn" => libc::NI_NOFQDN,
            "numerichost" => libc::NI_NUMERICHOST,
            "numericserv" => libc::NI_NUMERICSERV,
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            "idn" => libc::NI_IDN,
            _ => return None,
        };
        cur = tl.raw(BIF_RAW);
    }
    Some(flags)
}

/// `prim_net:nif_getnameinfo/2`: the host's
/// resolver names an address and port, as OTP's `nif_getnameinfo` does.
pub fn cbif_prim_net_getnameinfo_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    static CALLSITE: OnceLock<u64> = OnceLock::new();
    let [sa_v, flags_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(sa) = decode_sockaddr(env.ctx, env.meta.atoms, sa_v.raw(BIF_RAW)) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let Some(flags) = decode_nameinfo_flags(env, flags_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let addr = alloc_binary_raw(&mut env.ctx.heap, &sockaddr_bytes(&sa));
    let id =
        *CALLSITE.get_or_init(|| register_dirty_callsite(TypedDirtySchedule::Io, 2, name_info));
    on_dirty_io(env, id, &[addr, RawWord::small(i64::from(flags))])
}

/// The dirty half of `getnameinfo`: sockaddr bytes and `NI_*` flags.
fn name_info(
    slabs: &[DetachedTermSlab],
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
) -> DirtyTypedOutcome {
    let args = WorkerArgs {
        slabs,
        atoms,
        resources,
    };
    let reply = args.get::<Bytes>(0).and_then(|addr| {
        let flags = i32::try_from(args.get::<i64>(1)?).map_err(|_| BifErr::BadArg)?;
        Ok(match getnameinfo_blocking(addr.as_slice(), flags) {
            Ok((host, service)) => tagged(
                "ok",
                map(vec![
                    ("host", charlist(&host)),
                    ("service", charlist(&service)),
                ]),
            ),
            Err(NameInfoError::Reason(reason)) => tagged("error", atom(reason)),
            Err(NameInfoError::Errno(e)) => tagged("error", atom(io_reason(&e))),
        })
    });
    args.reply(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(family: i32, socktype: i32, protocol: i32) -> AddrInfoOwned {
        AddrInfoOwned {
            family,
            socktype,
            protocol,
            addr: SockAddrOwned::Other,
        }
    }

    fn field(term: &Term, key: &str) -> Term {
        let Term::Map(pairs) = term else {
            panic!("address info is a map: {term:?}");
        };
        pairs
            .iter()
            .find(|(k, _)| *k == atom(key))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("address info has {key}: {term:?}"))
    }

    #[test]
    fn address_info_names_types_and_families_as_socket_info_does() {
        let rdm = addr_info_term(&node(libc::AF_UNIX, libc::SOCK_RDM, 0));
        assert_eq!(field(&rdm, "socktype"), atom("rdm"));
        assert_eq!(field(&rdm, "family"), atom("local"));
        let any = addr_info_term(&node(libc::AF_INET, 0, 0));
        assert_eq!(field(&any, "socktype"), atom("any"));
        let unnamed = addr_info_term(&node(4242, 4243, 0));
        assert_eq!(field(&unnamed, "family"), int(4242));
        assert_eq!(field(&unnamed, "socktype"), int(4243));
    }

    #[test]
    fn address_info_leaves_the_protocol_a_number_for_prim_net_to_name() {
        let tcp = addr_info_term(&node(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_TCP));
        assert_eq!(field(&tcp, "protocol"), int(i64::from(libc::IPPROTO_TCP)));
    }
}
