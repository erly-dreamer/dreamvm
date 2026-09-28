//! Classic inet name and address resolution.
//!
//! OTP routes these operations through `inet_gethost_native` or `prim_inet`.
//! DREAM does not host that port program, so this module intercepts the public
//! cross-module entry points. Forward lookup uses the OS resolver through
//! Tokio; reverse lookup covers the hosts file and OTP's loopback self-entry.
//! Both OS resolver calls and local filesystem lookups leave the scheduler
//! through native traps; only validation and result construction run in-slot.
//!
//! # Why a BIF and not bytecode
//!
//! `inet:getaddr/2` is pure Erlang, but it calls
//! the *internal* `gethostbyname_tm/3` (not the exported `gethostbyname/1,2`
//! that DREAM already intercepts), which bottoms out in
//! `inet_gethost_native:gethostbyname/1`, a C port program DREAM has no
//! driver for. A same-module call does not pass through DREAM's BIF dispatch,
//! so the host intercepts `getaddr/2` as a whole and preserves the tuple-family
//! validation (`einval` / `eafnosupport`) that bytecode handles today.
//!
//! # Reverse-DNS scope (`inet_gethost_native`)
//!
//! OTP's default resolver `lookup` is `[native]`, so `gethostbyaddr/1,2` does a
//! PTR query via `getnameinfo` in the `inet_gethost_native` port program. DREAM
//! has no port program; a pure-Rust reverse path covers the common,
//! hermetic cases: the hosts file (`/etc/hosts`, which `nss-files` consults for
//! exactly these addresses) plus OTP's loopback self-entry special case
//! (`{127,0,0,1}` / `{0,0,0,0,0,0,0,1}` resolve to the local hostname even
//! when every method misses). Addresses without a hosts-file entry return
//! `{error,nxdomain}`. DREAM does not currently perform a general PTR query,
//! so an address that OTP resolves only through DNS differs.
//!
//! # Forward-resolution duplicate nuance
//!
//! `getaddr`/`getaddrs` resolve non-literal names via `tokio::net::lookup_host`
//! (OS `getaddrinfo`). Tokio requests a single socktype, so it collapses the
//! per-socktype duplicates that OTP's hint-less `getaddrinfo` enumeration
//! returns: e.g. `getaddrs("localhost", inet)` yields `[{127,0,0,1}]` here vs
//! OTP's `[{127,0,0,1},{127,0,0,1}]`. The *set* of resolved addresses is
//! identical; only duplicate multiplicity differs. `prim_net` uses direct
//! `getaddrinfo` FFI where its richer per-socktype result requires it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection, TermRef,
    TermRefListItem, TermRefListVisit,
};
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection, TermBuilder,
};
use dreamvm_term::{ReprView, Term};

use crate::atoms::{
    atom_eafnosupport, atom_einval, atom_error, atom_inet, atom_inet6, atom_nxdomain, atom_ok,
};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io};
use crate::trap::{trap_blocking_build, trap_io_build};

/// `{ok, Inner}`.
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

/// `{error, Reason}`.
fn error_tuple(reason: erly_symbols::Atom) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), Term::atom(reason)])
}

/// Build an ASCII string as an Erlang char list (`string()`).
fn charlist(s: &str) -> Term {
    s.chars().rev().fold(Term::nil(), |tail, ch| {
        Term::cons(Term::from(ch as i64), tail)
    })
}

/// An IP-address tuple: 4-tuple for v4, 8-tuple for v6.
fn ip_to_tuple(ip: IpAddr) -> Term {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            Term::tuple(o.iter().map(|&b| Term::from(b as i64)).collect())
        }
        IpAddr::V6(v6) => Term::tuple(
            v6.segments()
                .iter()
                .map(|&s| Term::from(s as i64))
                .collect(),
        ),
    }
}

/// Read the family argument: `inet` -> v4, `inet6` -> v6. Anything else is a
/// family DREAM cannot resolve here; OTP's tuple clauses answer `eafnosupport`
/// for a recognised tuple in the wrong family and `einval` for a bad string in
/// an unsupported family, so the caller distinguishes. Returns `None` for a
/// non-`inet`/`inet6` family atom (e.g. `any`, `local`).
fn family_wants_v6(family: &Term) -> Option<bool> {
    match family.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "inet" => Some(false),
            "inet6" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

/// The result of classifying a `getaddr`/`getaddrs` Host argument.
enum HostArg {
    /// A syntactically valid IP-address tuple (already resolved).
    Ip(IpAddr),
    /// A tuple shaped like an address but out of range -> `{error,einval}`.
    BadTuple,
    /// A host name / IP-literal string to resolve via the OS resolver.
    Name(String),
    /// Not a tuple and not a `visible_string()` -> `{error,einval}`.
    Invalid,
}

/// Validate a `getaddr`/`getaddrs` Host argument, mirroring
/// `inet:getaddrs_tm/3`:
///
/// - a 4-tuple of `0..=255` ints -> a v4 `IpAddr`; otherwise `BadTuple`;
/// - an 8-tuple of `0..=65535` ints -> a v6 `IpAddr`; otherwise `BadTuple`;
/// - an atom -> `atom_to_list` then string handling;
/// - a string/binary that is a `visible_string()` (every char `0x21..=0x7e`)
///   -> `Name`; otherwise `Invalid`.
fn classify_host(host: &Term) -> HostArg {
    match host.view() {
        ReprView::Tuple(elems) => match elems.len() {
            4 => match read_ints(elems, 255) {
                Some(v) => HostArg::Ip(IpAddr::from([
                    v[0] as u8, v[1] as u8, v[2] as u8, v[3] as u8,
                ])),
                None => HostArg::BadTuple,
            },
            8 => match read_ints(elems, 0xFFFF) {
                Some(v) => {
                    let mut s = [0u16; 8];
                    for (slot, &x) in s.iter_mut().zip(v.iter()) {
                        *slot = x as u16;
                    }
                    HostArg::Ip(IpAddr::from(s))
                }
                None => HostArg::BadTuple,
            },
            _ => HostArg::Invalid,
        },
        ReprView::Atom(a) => name_from_str(a.atom().as_str()),
        ReprView::Binary(b) => match std::str::from_utf8(b) {
            Ok(s) => name_from_str(s),
            Err(_) => HostArg::Invalid,
        },
        ReprView::Cons(_, _) | ReprView::Nil => match crate::tcp::collect_list_bytes_pub(host) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(s) => name_from_str(&s),
                Err(_) => HostArg::Invalid,
            },
            Err(_) => HostArg::Invalid,
        },
        _ => HostArg::Invalid,
    }
}

/// `visible_string/1`: every char in `0x21..=0x7e`.
/// An empty string is a `visible_string()` in OTP but resolves to nothing.
fn name_from_str(s: &str) -> HostArg {
    if s.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        HostArg::Name(s.to_string())
    } else {
        HostArg::Invalid
    }
}

/// Read every tuple element as a non-negative int in `0..=max`. `None` if any
/// element is out of range or not an integer (matches OTP's `?ip`/`?ip6` guard,
/// which rejects negatives via the `band (bnot mask)` test).
fn read_ints(elems: &[Term], max: i64) -> Option<Vec<i64>> {
    elems
        .iter()
        .map(|e| match e.view() {
            ReprView::Int(i) if (0..=max).contains(&i) => Some(i),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// inet:getaddr/2, inet:getaddrs/2
// ---------------------------------------------------------------------------

/// `inet:getaddr(Host, Family) -> {ok, ip_address()} | {error, posix()}`
///
/// First address of `getaddrs/2`. OTP: `inet:getaddr/2` delegates to
/// `getaddr_tm/3` -> `getaddrs_tm/3`.
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddr", arity = 2, cost = 30)]
pub fn bif_getaddr_2(host: Term, family: Term) -> Result<NativeOutcome, Exception> {
    resolve_addrs(host, family, /* first_only = */ true)
}

/// `inet:getaddrs(Host, Family) -> {ok, [ip_address()]} | {error, posix()}`
///
/// OTP: `inet:getaddrs/2` delegates to `getaddrs_tm/3`.
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddrs", arity = 2, cost = 30)]
pub fn bif_getaddrs_2(host: Term, family: Term) -> Result<NativeOutcome, Exception> {
    resolve_addrs(host, family, /* first_only = */ false)
}

/// `inet:getaddr_tm(Host, Family, Timer) -> {ok, ip_address()} | {error, posix()}`
///
/// The timer-bearing internal entry point `gen_tcp`/`ssh`/`inet_tcp:getaddr/2`
/// call. It is *exported* from `inet` and dispatches the same `getaddrs_tm/3`
/// body as `getaddr/2`, so a literal-IP or hosts-file lookup resolves
/// identically; the only difference is the extra `Timer` argument. DREAM has no
/// `inet_gethost_native` port, so the bytecode path crashes
/// `{could_not_start_server,inet_gethost_native}` for *every* argument (even a
/// literal IP) once `lookup` is `[native]`. This intercept resolves it in pure
/// Rust like `getaddr/2`; the `Timer` is dropped (the literal / loopback /
/// hosts-file cases are synchronous and the name case traps, neither honouring
/// a BEAM-level deadline, the same stance the non-`_tm` intercept takes).
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddr_tm", arity = 3, cost = 30)]
pub fn bif_getaddr_tm_3(
    host: Term,
    family: Term,
    _timer: Term,
) -> Result<NativeOutcome, Exception> {
    resolve_addrs(host, family, /* first_only = */ true)
}

fn resolve_addrs(host: Term, family: Term, first_only: bool) -> Result<NativeOutcome, Exception> {
    let want_v6 = family_wants_v6(&family);
    match classify_host(&host) {
        // A valid IP-address tuple: only "syntactic" validation + family check
        // (`getaddrs_tm({A,B,C,D}=IP, Fam, _)`). The address is returned
        // verbatim if the family matches, `eafnosupport` otherwise -- the OS
        // resolver is never consulted.
        HostArg::Ip(ip) => {
            let family_ok = match want_v6 {
                Some(true) => ip.is_ipv6(),
                Some(false) => ip.is_ipv4(),
                None => false, // `any` / other: neither inet nor inet6 -> eafnosupport
            };
            let term = if family_ok {
                let addr = ip_to_tuple(ip);
                ok_tuple(if first_only {
                    addr
                } else {
                    Term::cons(addr, Term::nil())
                })
            } else {
                error_tuple(atom_eafnosupport())
            };
            wrap(term)
        }
        // A tuple shaped like an address but out of range -> einval.
        HostArg::BadTuple => wrap(error_tuple(atom_einval())),
        // A non-string, non-tuple argument (or a string with non-visible
        // chars) -> einval, mirroring `getaddrs_tm`'s `visible_string` gate.
        HostArg::Invalid => wrap(error_tuple(atom_einval())),
        // A host name / IP-literal string. An unsupported family (`any`, etc.)
        // reaches `gethostbyname_tm` which rejects it as `einval` (matches OTP).
        HostArg::Name(name) => {
            let Some(want_v6) = want_v6 else {
                return wrap(error_tuple(atom_einval()));
            };
            // An IP literal resolves without a network round-trip; answer it
            // synchronously (no task spawn, no runtime requirement). The
            // family must match or it filters to empty -> nxdomain, mirroring
            // OTP's `getaddr("127.0.0.1", inet6) => {error,nxdomain}`.
            if let Ok(ip) = name.parse::<IpAddr>() {
                let matches = if want_v6 { ip.is_ipv6() } else { ip.is_ipv4() };
                return wrap(if matches {
                    addrs_ok(&[ip], first_only)
                } else {
                    error_tuple(atom_nxdomain())
                });
            }
            // Split the OS resolve from the BUILD (#53): carry the raw
            // `Vec<IpAddr>` across the trap boundary and cons the `{ok, [ip()]}`
            // list spine in-slot at resume (in the `build` closure) so it is
            // GC-reclaimable rather than off-slot immortal. Bounded (address
            // count per lookup), but folded into the uniform split.
            trap_io_build(
                async move { resolve_host(&name, want_v6).await },
                move |addrs| match addrs {
                    Some(addrs) if !addrs.is_empty() => addrs_ok(&addrs, first_only),
                    _ => error_tuple(atom_nxdomain()),
                },
                #[cfg(feature = "term-heap-kernel-migration")]
                move |addrs, builder| build_addrs_result(addrs, first_only, builder),
            )
        }
    }
}

/// Resolve `name` (a non-literal host name) to addresses of the requested
/// family via the OS resolver (`getaddrinfo`, through
/// `tokio::net::lookup_host`). Returns `None` on resolver failure, `Some(vec)`
/// (possibly empty if the family filtered all addresses out) on success.
async fn resolve_host(name: &str, want_v6: bool) -> Option<Vec<IpAddr>> {
    match tokio::net::lookup_host((name, 0u16)).await {
        Ok(it) => Some(
            it.map(|sa| sa.ip())
                .filter(|ip| if want_v6 { ip.is_ipv6() } else { ip.is_ipv4() })
                .collect(),
        ),
        Err(_) => None,
    }
}

/// `{ok, ip()}` (getaddr) or `{ok, [ip()]}` (getaddrs) for a non-empty,
/// already-family-filtered address list.
fn addrs_ok(addrs: &[IpAddr], first_only: bool) -> Term {
    if first_only {
        ok_tuple(ip_to_tuple(addrs[0]))
    } else {
        let list = addrs
            .iter()
            .rev()
            .fold(Term::nil(), |tail, ip| Term::cons(ip_to_tuple(*ip), tail));
        ok_tuple(list)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_addrs_result(
    addrs: Option<Vec<IpAddr>>,
    first_only: bool,
    builder: &mut TermBuilder<'_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(addrs) = addrs.filter(|addrs| !addrs.is_empty()) else {
        return crate::selected_build::error_result(builder, atom_nxdomain());
    };
    let value = if first_only {
        crate::selected_build::ip(builder, addrs[0])?
    } else {
        let mut values = Vec::new();
        values
            .try_reserve_exact(addrs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for address in addrs {
            values.push(crate::selected_build::ip(builder, address)?);
        }
        crate::selected_build::list(builder, &values)?
    };
    let result = crate::selected_build::ok_value(builder, value)?;
    builder.select_result(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedForwardHost {
    Direct(IpAddr),
    Name(String),
    Invalid,
}

/// OTP's tuple clauses precede the `visible_string/1` clause. Only atoms and
/// proper ASCII-visible lists can reach name resolution; binaries cannot.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_forward_host(
    host: TermRef<'_>,
) -> Result<SelectedForwardHost, SelectedReverseAddressFailure> {
    if selected_reverse_projection(host.tuple_arity())?.is_some() {
        return selected_reverse_address(host).map(|address| {
            address.map_or(SelectedForwardHost::Invalid, SelectedForwardHost::Direct)
        });
    }
    if let Some(atom) = selected_reverse_projection(host.as_atom())? {
        let name = atom.as_str();
        if !name.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Ok(SelectedForwardHost::Invalid);
        }
        let mut copy = String::new();
        copy.try_reserve_exact(name.len())
            .map_err(|_| SelectedReverseAddressFailure::SystemLimit)?;
        copy.push_str(name);
        return Ok(SelectedForwardHost::Name(copy));
    }
    if !matches!(
        selected_reverse_projection(host.class())?,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return Ok(SelectedForwardHost::Invalid);
    }
    let mut bytes = Vec::new();
    let mut allocation_failed = false;
    let mut invalid = false;
    let end = selected_reverse_projection(host.visit_list(usize::MAX, |item| {
        let TermRefListItem::Element(value) = item else {
            invalid = true;
            return false;
        };
        match value.as_small() {
            Some(byte @ 0x21..=0x7e) if bytes.try_reserve(1).is_ok() => {
                bytes.push(byte as u8);
                true
            }
            Some(0x21..=0x7e) => {
                allocation_failed = true;
                false
            }
            _ => {
                invalid = true;
                false
            }
        }
    }))?;
    if allocation_failed {
        return Err(SelectedReverseAddressFailure::SystemLimit);
    }
    if invalid || !matches!(end, TermRefListVisit::Proper { .. }) {
        return Ok(SelectedForwardHost::Invalid);
    }
    Ok(SelectedForwardHost::Name(
        String::from_utf8(bytes).expect("visible ASCII bytes are UTF-8"),
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedAddrsReply {
    Addresses(Vec<IpAddr>),
    Nxdomain,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedAddrsResume(SelectedAddrsReply);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedAddrsResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.0 {
            SelectedAddrsReply::SystemLimit => {
                context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })
            }
            reply => context.return_term(move |builder, roots| {
                debug_assert!(roots.is_empty());
                match reply {
                    SelectedAddrsReply::Addresses(addresses) => {
                        build_addrs_result(Some(addresses), false, builder)
                    }
                    SelectedAddrsReply::Nxdomain => {
                        crate::selected_build::error_result(builder, atom_nxdomain())
                    }
                    SelectedAddrsReply::SystemLimit => unreachable!("handled above"),
                }
            }),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_addrs_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: SelectedAddrsReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        SelectedAddrsReply::SystemLimit => {
            selected_hostname_raise(call, ExceptionSpec::SystemLimit)
        }
        reply => call
            .return_built(args, &[], move |builder| match reply {
                SelectedAddrsReply::Addresses(addresses) => {
                    build_addrs_result(Some(addresses), false, builder)
                }
                SelectedAddrsReply::Nxdomain => {
                    crate::selected_build::error_result(builder, atom_nxdomain())
                }
                SelectedAddrsReply::SystemLimit => unreachable!("handled above"),
            })
            .unwrap_or_else(|failure| {
                selected_hostname_raise(call, selected_hostname_install_exception(failure))
            }),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_one_address_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    address: IpAddr,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut addresses = Vec::new();
    if addresses.try_reserve_exact(1).is_err() {
        return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
    }
    addresses.push(address);
    selected_addrs_terminal(call, args, SelectedAddrsReply::Addresses(addresses))
}

/// Keep the resolver's address order, including repeated addresses. The
/// worker owns only Rust IP identities and never constructs a BEAM list.
#[cfg(feature = "term-heap-kernel-migration")]
async fn selected_resolve_host(name: String, want_v6: bool) -> SelectedAddrsReply {
    let lookup = match tokio::net::lookup_host((name.as_str(), 0u16)).await {
        Ok(lookup) => lookup,
        Err(_) => return SelectedAddrsReply::Nxdomain,
    };
    let mut addresses = Vec::new();
    for address in lookup.map(|socket| socket.ip()) {
        if address.is_ipv6() != want_v6 {
            continue;
        }
        if addresses.try_reserve(1).is_err() {
            return SelectedAddrsReply::SystemLimit;
        }
        addresses.push(address);
    }
    if addresses.is_empty() {
        SelectedAddrsReply::Nxdomain
    } else {
        SelectedAddrsReply::Addresses(addresses)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_addrs_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        crate::selected_build::error_result(builder, reason)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

/// `inet:getaddrs_tm/3` is exported, and its private lookup-list path owns
/// resolver policy. The selected entry keeps only lexical host data across a
/// trap; the ordered address list is built after owner resume.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddrs_tm", arity = 3, cost = 30)]
pub fn bif_getaddrs_tm_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let host = match args.with_term_ref(0, selected_forward_host) {
        Ok(Ok(host)) => host,
        Ok(Err(SelectedReverseAddressFailure::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedReverseAddressFailure::Corrupt)) | Err(_) => {
            return selected_hostname_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let want_v6 = match args.with_term_ref(1, |family| family.as_atom()) {
        Ok(Ok(Some(family))) => match family.as_str() {
            "inet" => Some(false),
            "inet6" => Some(true),
            _ => None,
        },
        Ok(Ok(None)) => None,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_hostname_raise(call, ExceptionSpec::RustPanic),
    };
    match host {
        SelectedForwardHost::Invalid => selected_addrs_error(call, args, atom_einval()),
        SelectedForwardHost::Direct(address) => {
            if want_v6 != Some(address.is_ipv6()) {
                return selected_addrs_error(call, args, atom_eafnosupport());
            }
            selected_one_address_terminal(call, args, address)
        }
        SelectedForwardHost::Name(name) => {
            let Some(want_v6) = want_v6 else {
                return selected_addrs_error(call, args, atom_einval());
            };
            let literal = if want_v6 {
                name.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
            } else {
                crate::address::parse_ipv4_relaxed(&name).map(IpAddr::V4)
            };
            if let Some(address) = literal {
                return selected_one_address_terminal(call, args, address);
            }
            match trap_io(
                selected_resolve_host(name, want_v6),
                || SelectedAddrsReply::Nxdomain,
                |reply| Box::new(SelectedAddrsResume(reply)),
                || Box::new(SelectedAddrsResume(SelectedAddrsReply::Nxdomain)),
            ) {
                Ok(InetTrapAdmission::Immediate(reply)) => {
                    selected_addrs_terminal(call, args, reply)
                }
                Ok(InetTrapAdmission::Trap(future)) => {
                    dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
                }
                Err(InetTrapAdmissionError::NoRuntime) => {
                    selected_hostname_raise(call, ExceptionSpec::NoRuntime)
                }
                Err(InetTrapAdmissionError::Storage) => {
                    selected_hostname_raise(call, ExceptionSpec::SystemLimit)
                }
            }
        }
    }
}

/// Wrap an already-computed term as a `NativeOutcome` (no I/O). Used for the
/// validation arms so they return without trapping.
fn wrap(term: Term) -> Result<NativeOutcome, Exception> {
    Ok(NativeOutcome::Return(term))
}

// ---------------------------------------------------------------------------
// inet:gethostbyaddr/1,2  (reverse DNS -- the inet_gethost_native path)
// ---------------------------------------------------------------------------

/// `inet:gethostbyaddr(Address) -> {ok, hostent()} | {error, posix()}`
///
/// OTP: `inet:gethostbyaddr/1` delegates to `gethostbyaddr_tm/2` ->
/// `inet_gethost_native:gethostbyaddr/1`. See the module doc for the reverse
/// resolution scope.
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr", arity = 1, cost = 30)]
pub fn bif_gethostbyaddr_1(address: Term) -> Result<NativeOutcome, Exception> {
    gethostbyaddr_impl(address)
}

/// `inet:gethostbyaddr(Address, Timeout) -> {ok, hostent()} | {error, posix()}`
///
/// DREAM's reverse path is local (hosts file / loopback), so the timeout never
/// fires; it is accepted and ignored, matching OTP for the cases resolved here.
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr", arity = 2, cost = 30)]
pub fn bif_gethostbyaddr_2(address: Term, _timeout: Term) -> Result<NativeOutcome, Exception> {
    gethostbyaddr_impl(address)
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedReverseAddressFailure {
    SystemLimit,
    Corrupt,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_reverse_projection<T>(
    result: Result<T, RegionSetTermProjectionRejection>,
) -> Result<T, SelectedReverseAddressFailure> {
    result.map_err(|failure| match failure {
        RegionSetTermProjectionRejection::Allocation => SelectedReverseAddressFailure::SystemLimit,
        _ => SelectedReverseAddressFailure::Corrupt,
    })
}

/// Project one reverse-address argument while the call still owns its roots.
/// The worker receives only the copied IP identity, never a resident word.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_reverse_address(
    address: TermRef<'_>,
) -> Result<Option<IpAddr>, SelectedReverseAddressFailure> {
    if let Some(arity) = selected_reverse_projection(address.tuple_arity())? {
        let mut fields = [0u16; 8];
        match arity {
            4 | 8 => {
                for (index, field) in fields[..arity].iter_mut().enumerate() {
                    let Some(Some(number)) = selected_reverse_projection(
                        address.with_tuple_element(index, |value| value.as_small()),
                    )?
                    else {
                        return Ok(None);
                    };
                    let max = if arity == 4 { 255 } else { 65535 };
                    if !(0..=max).contains(&number) {
                        return Ok(None);
                    }
                    *field = number as u16;
                }
                return Ok(Some(if arity == 4 {
                    IpAddr::V4(Ipv4Addr::new(
                        fields[0] as u8,
                        fields[1] as u8,
                        fields[2] as u8,
                        fields[3] as u8,
                    ))
                } else {
                    IpAddr::V6(Ipv6Addr::from(fields))
                }));
            }
            _ => return Ok(None),
        }
    }
    if let Some(atom) = selected_reverse_projection(address.as_atom())? {
        return Ok(atom.as_str().parse().ok());
    }
    if let Some(bytes) = selected_reverse_projection(address.as_binary_bytes())? {
        return Ok(std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse().ok()));
    }
    if !matches!(
        selected_reverse_projection(address.class())?,
        LexicalTermClass::ListCell | LexicalTermClass::Nil
    ) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let mut invalid = false;
    let mut allocation_failed = false;
    let end = selected_reverse_projection(address.visit_list(usize::MAX, |item| {
        let TermRefListItem::Element(value) = item else {
            invalid = true;
            return false;
        };
        match value.as_small() {
            Some(byte @ 0..=255) if bytes.try_reserve(1).is_ok() => {
                bytes.push(byte as u8);
                true
            }
            Some(0..=255) => {
                allocation_failed = true;
                false
            }
            _ => {
                invalid = true;
                false
            }
        }
    }))?;
    if allocation_failed {
        return Err(SelectedReverseAddressFailure::SystemLimit);
    }
    if invalid || !matches!(end, TermRefListVisit::Proper { .. }) {
        return Ok(None);
    }
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.parse().ok()))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedReverseResume {
    name: Option<String>,
    address: IpAddr,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedReverseResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            build_reverse_result(self.name, self.address, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_reverse_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    name: Option<String>,
    address: IpAddr,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        build_reverse_result(name, address, builder)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
/// The exported timer-bearing reverse entry point. OTP's arity-3 form is a
/// private lookup-list helper. The local path keeps the timer opaque.
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr_tm", arity = 2, cost = 30)]
pub fn bif_gethostbyaddr_tm_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let address = match args.with_term_ref(0, selected_reverse_address) {
        Ok(Ok(Some(address))) => address,
        Ok(Ok(None)) => {
            return call
                .return_built(args, &[], |builder| {
                    crate::selected_build::error_result(builder, atom_einval())
                })
                .unwrap_or_else(|failure| {
                    selected_hostname_raise(call, selected_hostname_install_exception(failure))
                });
        }
        Ok(Err(SelectedReverseAddressFailure::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedReverseAddressFailure::Corrupt)) | Err(_) => {
            return selected_hostname_raise(call, ExceptionSpec::RustPanic);
        }
    };

    // The timer is opaque to the local hosts-file/loopback path. Reading the
    // hosts file may block, so an attributed process leaves its scheduler slot.
    if dreamvm_resources::async_bif::owning_pid_attribution().is_some() {
        match trap_blocking_build(
            move |cancel| {
                if cancel.is_cancelled() {
                    None
                } else {
                    local_reverse_name(address)
                }
            },
            move |name| Box::new(SelectedReverseResume { name, address }),
            move || {
                Box::new(SelectedReverseResume {
                    name: None,
                    address,
                })
            },
        ) {
            Ok(future) => dreamvm_bif_traits::NativeOutcome::TrapFuture(future),
            Err(_) => selected_hostname_raise(call, ExceptionSpec::SystemLimit),
        }
    } else if dreamvm_resources::async_bif::current_vm_state().is_none() {
        selected_reverse_terminal(call, args, local_reverse_name(address), address)
    } else {
        selected_hostname_raise(call, ExceptionSpec::RustPanic)
    }
}

fn gethostbyaddr_impl(address: Term) -> Result<NativeOutcome, Exception> {
    // The Address is an ip_address() tuple or a string/binary IP literal.
    // A non-address (bad tuple, garbage string, non-list) -> {error,einval},
    // matching OTP (a malformed reverse argument fails the IP parse).
    let ip = match classify_addr(&address) {
        Some(ip) => ip,
        None => return wrap(error_tuple(atom_einval())),
    };

    // Reading `/etc/hosts` (and, for the loopback fallback, the kernel hostname
    // file) may block on filesystem I/O. Preserve the current hosts-first
    // lookup and per-call freshness, but run it on DREAM's bounded blocking
    // pool so a slow mount cannot pin a scheduler slot. The worker returns
    // plain Rust data; the hostent term is built only after the process resumes.
    trap_blocking_build(
        move |_cancel| local_reverse_name(ip),
        move |name| match name {
            Some(name) => ok_tuple(make_hostent(&name, ip)),
            None => error_tuple(atom_nxdomain()),
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        move |name, builder| build_reverse_result(name, ip, builder),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_reverse_result(
    name: Option<String>,
    ip: IpAddr,
    builder: &mut TermBuilder<'_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(name) = name else {
        return crate::selected_build::error_result(builder, atom_nxdomain());
    };
    let tag = crate::selected_build::atom(builder, "hostent")?;
    let name = crate::selected_build::charlist(builder, name.as_bytes())?;
    let aliases = builder.nil()?;
    let address_type = builder.atom(if ip.is_ipv6() {
        atom_inet6()
    } else {
        atom_inet()
    })?;
    let address_length = builder.small(if ip.is_ipv6() { 16 } else { 4 })?;
    let address = crate::selected_build::ip(builder, ip)?;
    let address_list = crate::selected_build::list(builder, &[address])?;
    let hostent = crate::selected_build::tuple(
        builder,
        &[
            tag,
            name,
            aliases,
            address_type,
            address_length,
            address_list,
        ],
    )?;
    let result = crate::selected_build::ok_value(builder, hostent)?;
    builder.select_result(result)
}

/// Resolve the local reverse-lookup subset in OTP order.
///
/// The hosts file wins. If it misses, OTP's final lookup-list clause supplies
/// the machine hostname for loopback addresses. A general PTR query is outside
/// DREAM's current reverse-resolution scope.
fn local_reverse_name(ip: IpAddr) -> Option<String> {
    hosts_file_name_for(ip).or_else(|| ip.is_loopback().then(os_hostname).flatten())
}

/// Classify a `gethostbyaddr` Address: an ip_address() tuple or an IP-literal
/// string/binary. `None` for anything else (matches OTP's `{error,einval}`).
fn classify_addr(address: &Term) -> Option<IpAddr> {
    match address.view() {
        ReprView::Tuple(_) => match classify_host(address) {
            HostArg::Ip(ip) => Some(ip),
            _ => None,
        },
        ReprView::Atom(a) => a.atom().as_str().parse::<IpAddr>().ok(),
        ReprView::Binary(b) => std::str::from_utf8(b).ok()?.parse::<IpAddr>().ok(),
        ReprView::Cons(_, _) | ReprView::Nil => {
            let bytes = crate::tcp::collect_list_bytes_pub(address).ok()?;
            std::str::from_utf8(&bytes).ok()?.parse::<IpAddr>().ok()
        }
        _ => None,
    }
}

/// Build an OTP `hostent` record: `{hostent, Name, Aliases, AddrType, AddrLen,
/// AddrList}` (`lib/kernel/include/inet.hrl`). Reverse lookups carry a single
/// address and no aliases, matching OTP's `make_hostent/4` for the loopback /
/// hosts-file path.
fn make_hostent(name: &str, ip: IpAddr) -> Term {
    let hostent_atom: erly_symbols::Atom =
        erly_symbols::Atom::from_utf8(b"hostent").expect("static atom");
    let (addr_type, addr_len) = if ip.is_ipv6() {
        (atom_inet6(), 16i64)
    } else {
        (atom_inet(), 4i64)
    };
    Term::tuple(vec![
        Term::atom(hostent_atom),
        charlist(name),
        Term::nil(), // Aliases = []
        Term::atom(addr_type),
        Term::from(addr_len),
        Term::cons(ip_to_tuple(ip), Term::nil()),
    ])
}

/// First hostname mapped to `ip` in `/etc/hosts`, if any. The hosts file maps
/// `address  name [aliases...]`; the first name on a matching line is the
/// canonical reverse name (what `nss-files` returns).
fn hosts_file_name_for(ip: IpAddr) -> Option<String> {
    let contents = std::fs::read_to_string("/etc/hosts").ok()?;
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("");
        let mut fields = line.split_whitespace();
        let Some(addr_field) = fields.next() else {
            continue;
        };
        if addr_field.parse::<IpAddr>().ok() == Some(ip)
            && let Some(name) = fields.next()
        {
            return Some(name.to_string());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// inet:gethostname/0
// ---------------------------------------------------------------------------

/// `inet:gethostname() -> {ok, Hostname}`
///
/// OTP: `inet:gethostname/0` delegates to `prim_inet`/`net:gethostname()`,
/// shortened to the part before the first `.` (`do_gethostname/1`). DREAM has
/// no port driver, so the bytecode path returns the `"nohost.nodomain"`
/// fallback; this intercept reads the real OS hostname.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostname", arity = 0, cost = 3)]
pub fn bif_gethostname_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_hostname_terminal(call, args, os_hostname())
}

/// `inet:gethostname(Socket) -> {ok, Hostname}`
///
/// OTP: `inet:gethostname/1` delegates to `prim_inet:gethostname(Socket)`,
/// which returns the *full* (un-shortened) OS hostname. DREAM ships no port
/// driver, so the real bytecode path runs the `prim_inet:open` stub and
/// `gethostname/1` raises `function_clause` on a DREAM UDP-socket resource;
/// `inet_config:set_hostname/0` then catches nothing and the boot path falls
/// through to `set_hostname({ok,[]})`, which sets the resolver domain to
/// `"nodomain"`. That made `inet_db:res_option(domain)` return `"nodomain"`
/// (OTP returns `[]` on a dotless hostname) and `net_adm:localhost/0` append a
/// spurious `.nodomain` suffix that no longer resolves. This intercept returns
/// the real OS hostname so `set_hostname` splits it into `{Host, []}` and
/// leaves the domain empty, matching OTP on a box whose hostname has no dot.
///
/// OTP accepts either a classic socket port or `{'$inet', Module, Handle}`
/// with an atom module. DREAM's classic sockets are retained resources, while
/// the module-socket clause requires only its outer tuple and module atom.
/// Returns the full hostname (NOT shortened); `gethostname/0` shortens it.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostname", arity = 1, cost = 3)]
pub fn bif_gethostname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_hostname_socket) {
        Ok(Ok(SelectedHostnameSocket::Classic(resource))) => resource,
        Ok(Ok(SelectedHostnameSocket::Module)) => {
            return selected_hostname_terminal(call, args, os_hostname_full());
        }
        Ok(Ok(SelectedHostnameSocket::Invalid)) => {
            return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_hostname_raise(call, ExceptionSpec::RustPanic),
    };
    if crate::tcp::lookup_socket(&resource).is_none()
        && crate::tcp::lookup_listener(&resource).is_none()
        && !crate::udp::is_live_udp_socket(&resource)
    {
        if crate::tcp::is_closed_handle_pub(&resource) {
            return call
                .return_built(args, &[], |builder| {
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let einval = builder.atom(erly_symbols::Atom::known("einval"))?;
                    let result = builder.tuple(&[error, einval])?;
                    builder.select(result)
                })
                .unwrap_or_else(|failure| {
                    selected_hostname_raise(call, selected_hostname_install_exception(failure))
                });
        }
        return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
    }
    selected_hostname_terminal(call, args, os_hostname_full())
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedHostnameSocket {
    Classic(dreamvm_term::ResourceRef),
    Module,
    Invalid,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostname_socket(
    socket: TermRef<'_>,
) -> Result<SelectedHostnameSocket, RegionSetTermProjectionRejection> {
    if let Some(resource) = socket.retain_resource()? {
        return Ok(SelectedHostnameSocket::Classic(resource));
    }
    if socket.tuple_arity()? != Some(3) {
        return Ok(SelectedHostnameSocket::Invalid);
    }
    let tag = socket
        .with_tuple_element(0, |part| part.as_atom())?
        .transpose()?
        .flatten();
    let module = socket
        .with_tuple_element(1, |part| part.as_atom())?
        .transpose()?
        .flatten();
    if tag.is_some_and(|tag| tag.as_str() == "$inet") && module.is_some() {
        Ok(SelectedHostnameSocket::Module)
    } else {
        Ok(SelectedHostnameSocket::Invalid)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostname_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    name: Option<String>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = name.unwrap_or_else(|| "nohost.nodomain".to_string());
    call.return_built(args, &[], move |builder| {
        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
        let mut chars = builder.nil()?;
        for byte in name.as_bytes().iter().rev().copied() {
            let head = builder.small(i64::from(byte))?;
            chars = builder.cons(head, chars)?;
        }
        let result = builder.tuple(&[ok, chars])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostname_install_exception(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostname_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected hostname BIF installs at most one terminal")
}

/// The OS hostname, shortened to the part before the first `.` (OTP's
/// `do_gethostname/1` `splitwith($.)`). Reads `/proc/sys/kernel/hostname` on
/// Linux. Returns `None` only if the read fails (the caller then uses OTP's
/// `"nohost.nodomain"` fallback).
fn os_hostname() -> Option<String> {
    Some(
        os_hostname_full()?
            .split('.')
            .next()
            .unwrap_or_default()
            .to_string(),
    )
}

/// The full (un-shortened) OS hostname read from `/proc/sys/kernel/hostname`.
/// Returns `None` only if the read fails or the file is empty.
fn os_hostname_full() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// inet_config's host / domain derivation
// ---------------------------------------------------------------------------

/// What `inet_config` derives about this box: the hostname and resolver domain
/// that `inet_db:gethostname/0` and `inet_db:res_option(domain)` report once the
/// kernel application has started.
///
/// `net_kernel:create_hostpart/2` builds a node's host part from exactly this
/// pair, so a launcher that must name the node *before* the VM exists has to
/// derive the same two values from the same inputs. This type is that
/// derivation, kept in the crate that already owns DREAM's OS-resolver access
/// and the `inet:gethostname/0,1` intercepts feeding `inet_config:set_hostname/0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolverIdentity {
    /// The hostname as `inet_db:gethostname/0` reports it: the OS hostname up
    /// to the first `.`.
    pub hostname: String,
    /// The resolver domain as `inet_db:res_option(domain)` reports it. Empty
    /// when the resolver has none, which is the state OTP refuses a long node
    /// name in.
    pub domain: String,
}

/// The directory `inet_config` reads `resolv.conf` from: `$ERL_INET_ETC_DIR`
/// when set, `/etc` otherwise.
///
/// OTP reads this variable in both `inet_config:init/0` and
/// `inet_config:do_load_resolv/2` ("The Etc variable enables us to run tests
/// with other configuration files than the normal ones"). Honouring it keeps
/// the launcher's answer and `inet_db`'s answer derived from the same file
/// under test, instead of only on the default path.
fn resolver_etc_dir() -> PathBuf {
    std::env::var_os("ERL_INET_ETC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc"))
}

/// Derive [`ResolverIdentity`] from this box, in `inet_config:init/0`'s order.
pub fn resolver_identity() -> ResolverIdentity {
    resolver_identity_from(&resolver_etc_dir(), os_hostname_full, canonical_hostname_of)
}

/// Indirection so the derivation order can be tested without depending on the
/// host's own hostname, `/etc/resolv.conf`, or DNS.
fn resolver_identity_from(
    etc_dir: &Path,
    os_hostname: impl Fn() -> Option<String>,
    canonical: impl Fn(&str) -> Option<String>,
) -> ResolverIdentity {
    // 1. `inet_config:set_hostname/0`: the OS hostname, split at the first dot.
    //    An unreadable hostname takes OTP's `set_hostname({ok,[]})` path, which
    //    is `"nohost"` + `"nodomain"` -- the same fallback string the
    //    `inet:gethostname/0,1` intercepts above use.
    let (mut hostname, mut domain) =
        split_hostname(&os_hostname().unwrap_or_else(|| "nohost.nodomain".to_string()));

    // 2. `inet_config:do_load_resolv/2`: a `domain` line in `resolv.conf`
    //    replaces whatever the hostname implied. A `search` line does NOT --
    //    it feeds `res_search` alone, and `create_hostpart/2` never reads it.
    //    That asymmetry is the whole behaviour: a box carrying only `search`
    //    has no domain, and OTP refuses to name a long node on it.
    if let Some(from_file) = resolv_conf_domain(&etc_dir.join("resolv.conf")) {
        domain = from_file;
    }

    // 3. `inet_config:init/0`'s Linux recovery: with the domain still empty,
    //    resolve the hostname and adopt the canonical name. `set_hostname/1`
    //    re-splits it, so a canonical name without a dot replaces the hostname
    //    and leaves the domain empty (`set_search_dom([])` is a no-op).
    if domain.is_empty()
        && let Some(canonical_name) = canonical(&hostname)
    {
        let (canonical_host, canonical_domain) = split_hostname(&canonical_name);
        hostname = canonical_host;
        if !canonical_domain.is_empty() {
            domain = canonical_domain;
        }
    }

    ResolverIdentity { hostname, domain }
}

/// `inet_config:set_hostname/1`'s split: everything before the first `.` is the
/// host, everything after is the domain (empty when there is no dot).
fn split_hostname(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((host, domain)) => (host.to_owned(), domain.to_owned()),
        None => (name.to_owned(), String::new()),
    }
}

/// The `domain` option a `resolv.conf` sets, or `None` when it sets none.
///
/// Mirrors `inet_parse:resolv/2` over `inet_parse:split_line/1`: `#` ends a
/// line, space and tab separate tokens, and the `domain` clause matches
/// `["domain", Domain]` -- EXACTLY two tokens, so `domain a b` is skipped by the
/// catch-all rather than read as `a`. `search` is a different clause producing a
/// different option and is deliberately not consulted here.
///
/// The last `domain` line wins: `inet_db:add_rc_list/1` applies the parsed
/// options in file order and `{res_set, domain, D}` replaces rather than
/// accumulates.
fn resolv_conf_domain(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut domain = None;
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or_default();
        let tokens: Vec<&str> = body.split([' ', '\t']).filter(|t| !t.is_empty()).collect();
        if let ["domain", value] = tokens.as_slice() {
            domain = Some((*value).to_owned());
        }
    }
    domain
}

/// `getaddrinfo(3)`'s canonical name for `host`, or `None` off Unix where the
/// `inet_config` recovery step this serves is Linux-only anyway.
fn canonical_hostname_of(host: &str) -> Option<String> {
    #[cfg(unix)]
    {
        crate::net_nif::canonical_hostname(host)
    }
    #[cfg(not(unix))]
    {
        let _ = host;
        None
    }
}

#[cfg(test)]
mod tests {
    //! Every expected value here was captured live from OTP 29.0.5
    //! (`mise exec -- escript`, `inet:getaddr` / `getaddrs` / `gethostbyaddr` /
    //! `gethostname`). The pure-validation arms (tuple family, einval) are a
    //! true differential against C BEAM; the resolver arms exercise loopback
    //! and the hosts file, which are deterministic on a box with the standard
    //! `/etc/hosts` `127.0.0.1 localhost` entry.
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use dreamvm_error::NativeOutcome;
    use dreamvm_resources::{async_bif, blocking_pool};

    use super::*;

    /// Drive an async-or-sync NativeOutcome to its Term (off-slot path returns
    /// `Term` directly; see `trap::trap_io`).
    fn term_of(r: Result<NativeOutcome, Exception>) -> Term {
        match r.expect("bif ok") {
            NativeOutcome::Return(t) => t,
            other => panic!("expected an immediate term, got {other:?}"),
        }
    }

    fn v4(a: i64, b: i64, c: i64, d: i64) -> Term {
        Term::tuple(vec![
            Term::from(a),
            Term::from(b),
            Term::from(c),
            Term::from(d),
        ])
    }

    fn fam(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn test_pid() -> dreamvm_term::Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    /// `{error, Atom}` matcher.
    fn is_error(t: &Term, reason: &str) -> bool {
        match t.view() {
            ReprView::Tuple(top) if top.len() == 2 => {
                matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
                    && matches!(top[1].view(), ReprView::Atom(a) if a.atom().as_str() == reason)
            }
            _ => false,
        }
    }

    /// `{ok, Inner}` -> Inner.
    fn ok_inner(t: &Term) -> Term {
        let ReprView::Tuple(top) = t.view() else {
            panic!("expected a 2-tuple, got {t:?}");
        };
        assert_eq!(top.len(), 2, "expected {{ok, _}}");
        assert!(
            matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected ok tag, got {t:?}"
        );
        top[1].clone()
    }

    fn tuple_ints(t: &Term) -> Vec<i64> {
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected a tuple, got {t:?}");
        };
        elems
            .iter()
            .map(|e| match e.view() {
                ReprView::Int(i) => i,
                other => panic!("non-int element: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn getaddr_tuple_family_matches_otp() {
        // OTP 29.0.5:
        //   inet:getaddr({1,2,3,4}, inet)            => {ok,{1,2,3,4}}
        //   inet:getaddr({0,..,1}, inet)             => {error,eafnosupport}
        //   inet:getaddr({1,2,3,4}, inet6)           => {error,eafnosupport}
        //   inet:getaddr({1,2,3,4}, any)             => {error,eafnosupport}
        //   inet:getaddr({256,0,0,1}, inet)          => {error,einval}
        //   inet:getaddr(42, inet)                   => {error,einval}
        assert_eq!(
            tuple_ints(&ok_inner(&term_of(bif_getaddr_2_inner(
                v4(1, 2, 3, 4),
                fam("inet")
            )))),
            vec![1, 2, 3, 4]
        );
        let v6 = Term::tuple(
            (0..8)
                .map(|i| Term::from(if i == 7 { 1 } else { 0 }))
                .collect(),
        );
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(v6.clone(), fam("inet"))),
            "eafnosupport"
        ));
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(v4(1, 2, 3, 4), fam("inet6"))),
            "eafnosupport"
        ));
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(v4(1, 2, 3, 4), fam("any"))),
            "eafnosupport"
        ));
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(v4(256, 0, 0, 1), fam("inet"))),
            "einval"
        ));
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(Term::from(42i64), fam("inet"))),
            "einval"
        ));
    }

    #[test]
    fn getaddr_v6_tuple_in_v6_family() {
        // OTP: inet:getaddr({0,..,1}, inet6) => {ok,{0,0,0,0,0,0,0,1}}.
        let v6 = Term::tuple(
            (0..8)
                .map(|i| Term::from(if i == 7 { 1 } else { 0 }))
                .collect(),
        );
        assert_eq!(
            tuple_ints(&ok_inner(&term_of(bif_getaddr_2_inner(v6, fam("inet6"))))),
            vec![0, 0, 0, 0, 0, 0, 0, 1]
        );
    }

    #[test]
    fn getaddr_ip_literal_string_resolves() {
        // OTP: inet:getaddr("127.0.0.1", inet) => {ok,{127,0,0,1}}.
        // An IP literal resolves without a network round-trip, so this runs on
        // the off-slot sync path.
        assert_eq!(
            tuple_ints(&ok_inner(&term_of(bif_getaddr_2_inner(
                charlist("127.0.0.1"),
                fam("inet")
            )))),
            vec![127, 0, 0, 1]
        );
        // Wrong family for an IPv4 literal -> nxdomain (filtered to empty).
        // OTP: inet:getaddr("127.0.0.1", inet6) => {error,nxdomain}.
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(charlist("127.0.0.1"), fam("inet6"))),
            "nxdomain"
        ));
    }

    #[test]
    fn getaddr_bad_string_or_family_is_einval() {
        // OTP: inet:getaddr("127.0.0.1", any) => {error,einval} (family rejected
        // before resolution). A string with a space fails visible_string.
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(charlist("127.0.0.1"), fam("any"))),
            "einval"
        ));
        assert!(is_error(
            &term_of(bif_getaddr_2_inner(charlist("a b"), fam("inet"))),
            "einval"
        ));
    }

    #[test]
    fn getaddrs_ip_literal_returns_list() {
        // OTP: inet:getaddrs("127.0.0.1", inet) => {ok,[{127,0,0,1}]}.
        let inner = ok_inner(&term_of(bif_getaddrs_2_inner(
            charlist("127.0.0.1"),
            fam("inet"),
        )));
        let ReprView::Cons(head, tail) = inner.view() else {
            panic!("expected a list");
        };
        assert_eq!(tuple_ints(head), vec![127, 0, 0, 1]);
        assert!(matches!(tail.view(), ReprView::Nil));
        // Tuple form is also a singleton list.
        // OTP: inet:getaddrs({1,2,3,4}, inet) => {ok,[{1,2,3,4}]}.
        let inner2 = ok_inner(&term_of(bif_getaddrs_2_inner(v4(1, 2, 3, 4), fam("inet"))));
        let ReprView::Cons(h2, t2) = inner2.view() else {
            panic!("expected a list");
        };
        assert_eq!(tuple_ints(h2), vec![1, 2, 3, 4]);
        assert!(matches!(t2.view(), ReprView::Nil));
    }

    #[test]
    fn gethostbyaddr_loopback_yields_hostent() {
        // OTP: inet:gethostbyaddr({127,0,0,1}) =>
        //   {ok,{hostent,"localhost",[],inet,4,[{127,0,0,1}]}}.
        // The hosts file (`127.0.0.1 localhost`, universal on Linux) is
        // consulted before the loopback self-entry, so h_name is "localhost",
        // matching OTP's `native` resolver byte-for-byte.
        let inner = ok_inner(&term_of(bif_gethostbyaddr_1_inner(v4(127, 0, 0, 1))));
        let ReprView::Tuple(rec) = inner.view() else {
            panic!("expected hostent");
        };
        assert_eq!(rec.len(), 6);
        assert!(matches!(rec[0].view(), ReprView::Atom(a) if a.atom().as_str() == "hostent"));
        // h_name = "localhost".
        assert_eq!(
            crate::tcp::collect_list_bytes_pub(&rec[1]).unwrap(),
            b"localhost"
        );
        // Aliases = [].
        assert!(matches!(rec[2].view(), ReprView::Nil));
        // AddrType = inet, AddrLen = 4.
        assert!(matches!(rec[3].view(), ReprView::Atom(a) if a.atom().as_str() == "inet"));
        assert!(matches!(rec[4].view(), ReprView::Int(4)));
        // AddrList = [{127,0,0,1}].
        let ReprView::Cons(addr, atail) = rec[5].view() else {
            panic!("expected addr list");
        };
        assert_eq!(tuple_ints(addr), vec![127, 0, 0, 1]);
        assert!(matches!(atail.view(), ReprView::Nil));
    }

    /// A reverse lookup issued from a scheduler-attributed call must yield
    /// before reading `/etc/hosts`. The bounded blocking worker returns the
    /// plain hostname and the resumed process builds the hostent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attributed_gethostbyaddr_traps_and_completes() {
        let accounting = std::sync::Arc::new(
            blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        blocking_pool::set_current(std::sync::Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());
        let outcome =
            bif_gethostbyaddr_1_inner(v4(127, 0, 0, 1)).expect("reverse-lookup admission");
        async_bif::clear_current_pid();
        blocking_pool::clear_current();

        let NativeOutcome::Trap(mut trap) = outcome else {
            panic!("scheduler-attributed reverse lookup must trap, got {outcome:?}");
        };
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        let deadline = Instant::now() + Duration::from_secs(2);
        let completion = loop {
            match trap.as_mut().poll(&mut context) {
                Poll::Ready(completion) => break completion,
                Poll::Pending if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Poll::Pending => panic!("reverse-lookup trap did not complete"),
            }
        };

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = completion.expect("reverse-lookup completion");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let inner = ok_inner(&result);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let ReprView::Tuple(hostent) = inner.view() else {
            panic!("expected hostent, got {inner:?}");
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            crate::tcp::collect_list_bytes_pub(&hostent[1]).unwrap(),
            b"localhost"
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(matches!(
            completion,
            dreamvm_error::TrapCompletion::Resume(_)
        ));
        assert_eq!(
            accounting.in_flight(),
            0,
            "blocking-pool accounting must drain after completion"
        );
    }

    #[test]
    fn gethostbyaddr_v6_loopback_addr_type() {
        // OTP: inet:gethostbyaddr({0,0,0,0,0,0,0,1}) =>
        //   {ok,{hostent,_,[],inet6,16,[{0,0,0,0,0,0,0,1}]}}.
        let v6 = Term::tuple(
            (0..8)
                .map(|i| Term::from(if i == 7 { 1 } else { 0 }))
                .collect(),
        );
        let inner = ok_inner(&term_of(bif_gethostbyaddr_1_inner(v6)));
        let ReprView::Tuple(rec) = inner.view() else {
            panic!("expected hostent");
        };
        assert!(matches!(rec[3].view(), ReprView::Atom(a) if a.atom().as_str() == "inet6"));
        assert!(matches!(rec[4].view(), ReprView::Int(16)));
    }

    #[test]
    fn gethostbyaddr_bad_argument_is_einval() {
        // OTP: inet:gethostbyaddr({1,2,3})   => {error,einval}
        //      inet:gethostbyaddr({256,0,0,1})=> {error,einval}
        //      inet:gethostbyaddr(42)        => {error,einval}
        //      inet:gethostbyaddr("not-an-ip")=> {error,einval}
        assert!(is_error(
            &term_of(bif_gethostbyaddr_1_inner(Term::tuple(vec![
                Term::from(1i64),
                Term::from(2i64),
                Term::from(3i64),
            ]))),
            "einval"
        ));
        assert!(is_error(
            &term_of(bif_gethostbyaddr_1_inner(v4(256, 0, 0, 1))),
            "einval"
        ));
        assert!(is_error(
            &term_of(bif_gethostbyaddr_1_inner(Term::from(42i64))),
            "einval"
        ));
        assert!(is_error(
            &term_of(bif_gethostbyaddr_1_inner(charlist("not-an-ip"))),
            "einval"
        ));
    }

    #[test]
    fn gethostbyaddr_string_literal_resolves() {
        // OTP: inet:gethostbyaddr("127.0.0.1") =>
        //   {ok,{hostent,"localhost",[],inet,4,[{127,0,0,1}]}}.
        let inner = ok_inner(&term_of(bif_gethostbyaddr_1_inner(charlist("127.0.0.1"))));
        let ReprView::Tuple(rec) = inner.view() else {
            panic!("expected hostent");
        };
        assert_eq!(rec.len(), 6);
        assert!(matches!(rec[3].view(), ReprView::Atom(a) if a.atom().as_str() == "inet"));
    }

    /// The `_tm` variants are the timer-bearing resolver entry points
    /// `gen_tcp`/`ssh` reach for a literal IP. Before the intercept these
    /// crashed `{could_not_start_server,inet_gethost_native}` for *every*
    /// argument under `lookup=[native]`. The fix routes them through the same
    /// pure-Rust resolution as the non-`_tm` BIFs; these assert the OTP 29.0.5
    /// oracle (`inet:getaddr_tm` / `getaddrs_tm` / `gethostbyaddr_tm`).
    #[test]
    fn getaddr_tm_resolves_literal_ip() {
        // OTP: inet:getaddr_tm("127.0.0.1", inet, infinity) => {ok,{127,0,0,1}}.
        let inf = Term::atom(erly_symbols::Atom::from_utf8(b"infinity").unwrap());
        assert_eq!(
            tuple_ints(&ok_inner(&term_of(bif_getaddr_tm_3_inner(
                charlist("127.0.0.1"),
                fam("inet"),
                inf.clone()
            )))),
            vec![127, 0, 0, 1]
        );
        // Tuple verbatim. OTP: inet:getaddr_tm({127,0,0,1}, inet, infinity).
        assert_eq!(
            tuple_ints(&ok_inner(&term_of(bif_getaddr_tm_3_inner(
                v4(127, 0, 0, 1),
                fam("inet"),
                inf.clone()
            )))),
            vec![127, 0, 0, 1]
        );
        // Wrong family for an IPv4 literal -> nxdomain (the string path filters
        // to empty). OTP: inet:getaddr_tm("127.0.0.1", inet6, infinity)
        //   => {error,nxdomain}.
        assert!(is_error(
            &term_of(bif_getaddr_tm_3_inner(
                charlist("127.0.0.1"),
                fam("inet6"),
                inf
            )),
            "nxdomain"
        ));
    }

    // -- inet_config's host / domain derivation --------------------------------

    /// `resolv.conf`'s `domain` line is the only thing that sets the resolver
    /// domain. `search` sets `res_search` through a different `inet_parse`
    /// clause and a different `inet_db` request (`{listop,search,add,D}` versus
    /// `{res_set,domain,D}`), and `create_hostpart/2` never reads it. That is
    /// the whole reason `erl -name n` fails on a search-only host.
    #[test]
    fn only_a_domain_line_supplies_the_resolver_domain() {
        let dir = tempdir();
        let write = |body: &str| std::fs::write(dir.join("resolv.conf"), body).unwrap();
        let read = || resolv_conf_domain(&dir.join("resolv.conf"));

        write("search lincracy.internal\nnameserver 10.74.0.1\n");
        assert_eq!(read(), None, "a search list is not a domain");

        write("domain lincracy.internal\nnameserver 10.74.0.1\n");
        assert_eq!(read(), Some("lincracy.internal".to_owned()));

        // `inet_parse:resolv/2`'s clause is `["domain", Domain]` -- exactly two
        // tokens. Anything else falls to the `_ -> skip` catch-all.
        write("domain a b\n");
        assert_eq!(read(), None, "a three-token domain line is skipped");
        write("domain\n");
        assert_eq!(read(), None);

        // `split_line/1` ends a line at `#`, including mid-token.
        write("# domain commented.out\ndomain kept.example\t# trailing\n");
        assert_eq!(read(), Some("kept.example".to_owned()));
        write("domain cut#here\n");
        assert_eq!(read(), Some("cut".to_owned()));

        // `add_rc_list/1` applies options in file order and `res_set` replaces,
        // so the last `domain` line wins.
        write("domain first.example\ndomain second.example\n");
        assert_eq!(read(), Some("second.example".to_owned()));

        // A missing file is `warning("file not found")` in `load_resolv/2`, not
        // an error, and leaves the domain untouched.
        std::fs::remove_file(dir.join("resolv.conf")).unwrap();
        assert_eq!(read(), None);
    }

    /// `inet_config:init/0`'s order: the hostname split, then `resolv.conf`,
    /// then the Linux canonical-name recovery -- each later step overriding the
    /// earlier one, and the recovery running only while the domain is empty.
    #[test]
    fn the_derivation_follows_inet_configs_order() {
        let dir = tempdir();
        let no_canonical = |_: &str| None;

        // 1. An FQDN kernel hostname supplies both halves on its own.
        let id =
            resolver_identity_from(&dir, || Some("host.example.test".to_owned()), no_canonical);
        assert_eq!(id.hostname, "host");
        assert_eq!(id.domain, "example.test");

        // 2. `resolv.conf`'s domain replaces the one the hostname implied.
        std::fs::write(dir.join("resolv.conf"), "domain resolv.example\n").unwrap();
        let id =
            resolver_identity_from(&dir, || Some("host.example.test".to_owned()), no_canonical);
        assert_eq!(id.domain, "resolv.example");

        // A search-only file leaves the short hostname with no domain: the
        // state OTP refuses a long node name in.
        std::fs::write(dir.join("resolv.conf"), "search resolv.example\n").unwrap();
        let id = resolver_identity_from(&dir, || Some("mizu".to_owned()), no_canonical);
        assert_eq!(id.hostname, "mizu");
        assert_eq!(id.domain, "", "search does not qualify a long node name");

        // 3. The canonical-name recovery fires only with the domain still
        // empty. This is the mainstream Linux layout (Debian's
        // `127.0.1.1 host.example.com host`), where the kernel hostname is
        // short and the FQDN lives only in the hosts file.
        let id = resolver_identity_from(
            &dir,
            || Some("mizu".to_owned()),
            |host| {
                assert_eq!(host, "mizu", "the recovery resolves gethostname()");
                Some("mizu.canonical.test".to_owned())
            },
        );
        assert_eq!(id.hostname, "mizu");
        assert_eq!(id.domain, "canonical.test");

        // ... and not once `resolv.conf` has answered.
        std::fs::write(dir.join("resolv.conf"), "domain resolv.example\n").unwrap();
        let id = resolver_identity_from(
            &dir,
            || Some("mizu".to_owned()),
            |_| panic!("the recovery must not run with a domain already set"),
        );
        assert_eq!(id.domain, "resolv.example");

        // A canonical name without a dot replaces the hostname and leaves the
        // domain empty: `set_search_dom([])` is a no-op, not a clear.
        std::fs::remove_file(dir.join("resolv.conf")).unwrap();
        let id = resolver_identity_from(
            &dir,
            || Some("mizu".to_owned()),
            |_| Some("Mizu".to_owned()),
        );
        assert_eq!(id.hostname, "Mizu");
        assert_eq!(id.domain, "");

        // An unreadable kernel hostname takes `set_hostname({ok,[]})`'s
        // "nohost"/"nodomain" pair, the same fallback the `inet:gethostname/0,1`
        // intercepts use.
        let id = resolver_identity_from(&dir, || None, no_canonical);
        assert_eq!(id.hostname, "nohost");
        assert_eq!(id.domain, "nodomain");
    }

    /// A process-unique scratch directory; these tests write `resolv.conf`
    /// files and must not collide with a sibling worktree's run.
    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dream-resolv-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
