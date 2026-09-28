//! Native `prim_net` host for the modern `net` API.
//!
//! OTP's `net` module is a thin Erlang veneer over `prim_net`, which calls
//! into the `prim_net_nif` C NIF (part of `esock`). This module provides the
//! standard address, hostname, interface, interface-index, and service
//! lookups through native POSIX calls.
//!
//! DREAM does **not** implement the C `erl_nif` ABI. Instead this module
//! provides a native Rust host that drives the corresponding POSIX syscalls
//! directly.
//!
//! ## Why intercept the `prim_net` *public* API, not `nif_*`
//!
//! `net.erl` calls the `prim_net` public functions (`prim_net:getaddrinfo/2`,
//! `gethostname/0`, `getifaddrs/1`, ...) **cross-module** (`call_ext`), which is
//! what DREAM's merged BIF table dispatches. Those public functions then call
//! `nif_*` **locally**, and a local call bypasses BIF dispatch. So the public
//! functions are both what actually fires AND the point where we can substitute
//! a native body, skipping the preloaded-NIF machinery entirely. This mirrors
//! `socket_nif.rs` (the `prim_socket` host). One post-processing wrinkle:
//! `prim_net:getaddrinfo/2` maps the raw NIF's integer `protocol` field to an
//! atom via `prim_socket:p_get(protocols)`; intercepting the public function
//! bypasses that, so this host emits the `protocol` atom directly.
//!
//! ## Async stance (resilience: no `block_on` on a scheduler thread)
//!
//! All of these are fast local syscalls **except** name resolution:
//! `getaddrinfo(3)` performs DNS and can block for seconds. `getaddrinfo/2`
//! therefore offloads onto DREAM's bounded blocking pool and traps via
//! [`crate::trap::trap_blocking_build`] so a resolving process never occupies
//! a scheduler slot (the same discipline `inet:gethostbyname` follows). The interface /
//! service / hostname lookups touch only `/etc/services`, `/etc/hosts`, the
//! kernel interface table and `uname(2)`-class data, so they run synchronously.
//!
//! ## Necessary FFI
//!
//! No safe Rust wrapper exposes `getaddrinfo`'s full per-socktype enumeration
//! (`tokio::net::lookup_host` collapses it to one socktype), the `getifaddrs(3)`
//! interface table with link-layer detail, `getservby*` `/etc/services`
//! resolution, or the `if_name*` index mapping. This module is
//! `#[allow(unsafe_code)]`-scoped (module-isolated, audited) for that FFI, the
//! same pattern `getifaddrs.rs` and `raw_sockopt.rs` use.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::sync::{Mutex, OnceLock};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall,
    NativeCallInstallRejection, TermIntegerSignMagnitude, TermRef, TermRefListItem,
    TermRefListVisit,
};
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ASCII atom"))
}

fn int(n: i64) -> Term {
    Term::from(n)
}

fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![atom("ok"), inner])
}

fn err_atom(reason: &str) -> Term {
    Term::tuple(vec![atom("error"), atom(reason)])
}

/// Build an ASCII string as an Erlang char list (`string()`), the shape
/// `prim_net` returns for hostnames / interface names / service names.
fn charlist(s: &str) -> Term {
    charlist_bytes(s.as_bytes())
}

fn charlist_bytes(bytes: &[u8]) -> Term {
    bytes
        .iter()
        .copied()
        .rev()
        .fold(Term::nil(), |tail, b| Term::cons(int(b as i64), tail))
}

/// Build a proper Erlang list from a vector of terms.
fn list_from(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// Map a POSIX `errno` to the symbolic atom OTP's `esock_make_error_errno`
/// produces (the lowercase symbolic name). Only the values these calls actually
/// raise are mapped by name; anything else falls back to `einval`, which is the
/// value `prim_net_nif.c` uses for its own unmapped-error defaults.
fn errno_atom(errno: i32) -> Term {
    err_atom(errno_name(errno))
}

fn errno_name(errno: i32) -> &'static str {
    match errno {
        libc::ENODEV => "enodev",
        libc::ENXIO => "enxio",
        libc::ENOMEM => "enomem",
        libc::EAFNOSUPPORT => "eafnosupport",
        libc::ENOENT => "enoent",
        _ => "einval",
    }
}

// ---------------------------------------------------------------------------
// Charlist / argument extraction
// ---------------------------------------------------------------------------

/// The Erlang wrapper tests both argument shapes before the NIF decodes either
/// string. Keeping that order makes a bad list plus a non-list raise the
/// wrapper's `function_clause`, as in pinned `prim_net.erl`.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AiArgShape {
    List,
    Undefined,
    Other,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ai_arg_shape(args: BifArgs<'_>, ordinal: usize) -> Result<AiArgShape, ExceptionSpec> {
    let shape = args.with_term_ref(ordinal, |value| {
        Ok(match value.class()? {
            LexicalTermClass::Nil | LexicalTermClass::ListCell => AiArgShape::List,
            LexicalTermClass::Atom
                if value
                    .as_atom()?
                    .is_some_and(|atom| atom.as_str() == "undefined") =>
            {
                AiArgShape::Undefined
            }
            _ => AiArgShape::Other,
        })
    });
    match shape {
        Ok(Ok(shape)) => Ok(shape),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// `esock_decode_string` uses `enif_get_string` after the wrapper's list
/// guard. Every element must be a Latin-1 byte, and an embedded NUL truncates
/// the name passed to libc only after the entire list has been validated.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ai_arg(args: BifArgs<'_>, ordinal: usize) -> Result<CString, ExceptionSpec> {
    let parsed = args.with_term_ref(ordinal, |value| {
        let mut bytes = Vec::new();
        let mut invalid = false;
        let mut exhausted = false;
        let end = value.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(element) = item else {
                invalid = true;
                return false;
            };
            let Some(byte @ 0..=255) = element.as_small() else {
                invalid = true;
                return false;
            };
            if bytes.try_reserve(1).is_err() {
                exhausted = true;
                return false;
            }
            bytes.push(byte as u8);
            true
        });
        if exhausted {
            return Ok(Err(ExceptionSpec::SystemLimit));
        }
        if invalid {
            return Ok(Err(ExceptionSpec::Badarg));
        }
        match end? {
            TermRefListVisit::Proper { .. } => {
                if let Some(nul) = bytes.iter().position(|&byte| byte == 0) {
                    bytes.truncate(nul);
                }
                if bytes.try_reserve(1).is_err() {
                    return Ok(Err(ExceptionSpec::SystemLimit));
                }
                bytes.push(0);
                Ok(CString::from_vec_with_nul(bytes).map_err(|_| ExceptionSpec::Badarg))
            }
            TermRefListVisit::Improper { .. } | TermRefListVisit::Stopped { .. } => {
                Ok(Err(ExceptionSpec::Badarg))
            }
            TermRefListVisit::Limit { .. } | TermRefListVisit::Cycle { .. } => {
                Ok(Err(ExceptionSpec::RustPanic))
            }
        }
    });
    match parsed {
        Ok(Ok(Ok(name))) => Ok(name),
        Ok(Ok(Err(exception))) => Err(exception),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

// ---------------------------------------------------------------------------
// prim_net:gethostname/0
// ---------------------------------------------------------------------------

/// `prim_net:gethostname() -> {ok, string()} | {error, Reason}`
///
/// Returns the raw OS hostname (unshortened -- unlike `inet:gethostname/0`,
/// which truncates at the first dot). OTP: `prim_net_nif.c enet_gethostname`
/// (`gethostname(2)`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "gethostname", arity = 0, cost = 5)]
pub fn bif_pn_gethostname_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut buf = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buf.len()` bytes into `buf` and
    // NUL-terminates when there is room. The buffer outlives the call.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        // SAFETY: reading the thread-local errno is always sound.
        let reason = errno_name(unsafe { *libc::__errno_location() });
        return call
            .return_built(args, &[], move |builder| {
                let error = builder.atom(Atom::known("error"))?;
                let reason = builder.atom(Atom::known(reason))?;
                let result = builder.tuple(&[error, reason])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_hostname_raise(call, selected_hostname_install_exception(failure))
            });
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let mut chars = builder.nil()?;
        for byte in buf[..nul].iter().rev().copied() {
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
        .expect("one selected prim_net hostname BIF installs at most one terminal")
}

// ---------------------------------------------------------------------------
// prim_net:getaddrinfo/2  (traps -- DNS may block)
// ---------------------------------------------------------------------------

/// One resolved `addrinfo` node, copied out of the C list so no raw pointer
/// crosses an `await`.
struct AddrInfoOwned {
    family: i32,
    socktype: i32,
    protocol: i32,
    addr: SockAddrOwned,
}

/// A copied-out socket address. `getaddrinfo` only ever yields inet / inet6.
enum SockAddrOwned {
    V4 {
        port: u16,
        octets: [u8; 4],
    },
    V6 {
        port: u16,
        segs: [u16; 8],
        flowinfo: u32,
        scope_id: u32,
    },
    Other,
}

/// `prim_net:getaddrinfo(Host, Service) -> {ok, [address_info()]} | {error, _}`
///
/// `Host` / `Service` are `string() | undefined` (at least one is a string --
/// `net.erl`'s guard enforces it). Resolves via `getaddrinfo(3)` with NULL
/// hints, exactly as `prim_net_nif.c enet_getaddrinfo` does, so the per-socktype
/// enumeration (stream/tcp, dgram/udp, raw/ip, and the sctp entries when a
/// service is given) matches OTP's output verbatim.
///
/// OTP: `prim_net.erl getaddrinfo/2` -> `nif_getaddrinfo/3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "getaddrinfo", arity = 2, cost = 30)]
pub fn bif_pn_getaddrinfo_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let host_shape = match selected_ai_arg_shape(args, 0) {
        Ok(shape) => shape,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let service_shape = match selected_ai_arg_shape(args, 1) {
        Ok(shape) => shape,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    if host_shape == AiArgShape::Other
        || service_shape == AiArgShape::Other
        || (host_shape == AiArgShape::Undefined && service_shape == AiArgShape::Undefined)
    {
        return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
    }
    let host = if host_shape == AiArgShape::List {
        match selected_ai_arg(args, 0) {
            Ok(name) => Some(name),
            Err(exception) => return selected_hostname_raise(call, exception),
        }
    } else {
        None
    };
    let service = if service_shape == AiArgShape::List {
        match selected_ai_arg(args, 1) {
            Ok(name) => Some(name),
            Err(exception) => return selected_hostname_raise(call, exception),
        }
    } else {
        None
    };

    if dreamvm_resources::async_bif::owning_pid_attribution().is_some() {
        // DNS can block for seconds. The worker owns only C strings and copies
        // the libc result into plain host data; the parked process builds it
        // under its current destination roots on resume.
        match crate::trap::trap_blocking_build(
            move |cancel| {
                if cancel.is_cancelled() {
                    Err(libc::EAI_FAIL)
                } else {
                    getaddrinfo_blocking(host, service)
                }
            },
            |result| Box::new(SelectedGetaddrinfoResume(result)),
            || Box::new(SelectedGetaddrinfoResume(Err(libc::EAI_FAIL))),
        ) {
            Ok(future) => dreamvm_bif_traits::NativeOutcome::TrapFuture(future),
            Err(_) => selected_hostname_raise(call, ExceptionSpec::SystemLimit),
        }
    } else if dreamvm_resources::async_bif::current_vm_state().is_none() {
        // A direct off-slot call has no scheduler to starve or trap to resume.
        selected_getaddrinfo_terminal(call, args, getaddrinfo_blocking(host, service))
    } else {
        selected_hostname_raise(call, ExceptionSpec::RustPanic)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedGetaddrinfoResume(Result<Vec<AddrInfoOwned>, i32>);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedGetaddrinfoResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build_getaddrinfo(self.0, builder)
        })
    }
}

/// Drive `getaddrinfo(3)` and copy every node out into owned Rust values.
/// Returns the raw `EAI_*` code on failure (mapped to an atom by the caller).
fn getaddrinfo_blocking(
    host: Option<CString>,
    service: Option<CString>,
) -> Result<Vec<AddrInfoOwned>, i32> {
    let host_ptr = host.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let serv_ptr = service.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `host_ptr`/`serv_ptr` are either NULL or valid NUL-terminated C
    // strings that outlive the call. `getaddrinfo` allocates a list into `res`
    // which we free with `freeaddrinfo` before returning; no pointer escapes.
    let rc = unsafe { libc::getaddrinfo(host_ptr, serv_ptr, std::ptr::null(), &mut res) };
    if rc != 0 {
        return Err(rc);
    }
    let mut out = Vec::new();
    let mut cur = res;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node in the list `getaddrinfo` returned,
        // valid until `freeaddrinfo`. Field reads stay within the node and the
        // sockaddr it points at (bounded by `ai_addrlen`).
        let node = unsafe { &*cur };
        let addr = if node.ai_addr.is_null() {
            SockAddrOwned::Other
        } else {
            unsafe { read_sockaddr(node.ai_addr) }
        };
        if out.try_reserve(1).is_err() {
            // SAFETY: `res` still owns the complete libc list. No pointer has
            // escaped into `out`, whose entries contain copied scalar data.
            unsafe { libc::freeaddrinfo(res) };
            return Err(libc::EAI_MEMORY);
        }
        out.push(AddrInfoOwned {
            family: node.ai_family,
            socktype: node.ai_socktype,
            protocol: node.ai_protocol,
            addr,
        });
        cur = node.ai_next;
    }
    // SAFETY: `res` is the head `getaddrinfo` returned and has not been freed.
    unsafe { libc::freeaddrinfo(res) };
    Ok(out)
}

/// Copy an inet / inet6 sockaddr out of a raw pointer. Any other family is
/// `Other` (never produced by an inet/inet6 `getaddrinfo` query).
///
/// # Safety
/// `sa` must be a valid, non-null sockaddr pointer at least wide enough for its
/// family-specific struct.
unsafe fn read_sockaddr(sa: *const libc::sockaddr) -> SockAddrOwned {
    let family = unsafe { (*sa).sa_family } as i32;
    match family {
        libc::AF_INET => {
            let s = sa as *const libc::sockaddr_in;
            let sin = unsafe { &*s };
            SockAddrOwned::V4 {
                port: u16::from_be(sin.sin_port),
                octets: sin.sin_addr.s_addr.to_ne_bytes(),
            }
        }
        libc::AF_INET6 => {
            let s = sa as *const libc::sockaddr_in6;
            let sin6 = unsafe { &*s };
            SockAddrOwned::V6 {
                port: u16::from_be(sin6.sin6_port),
                segs: segments(sin6.sin6_addr.s6_addr),
                flowinfo: sin6.sin6_flowinfo,
                scope_id: sin6.sin6_scope_id,
            }
        }
        _ => SockAddrOwned::Other,
    }
}

/// Combine the 16 network-order bytes of an IPv6 address into 8 host-order
/// u16 segments (big-endian pairs), matching OTP's tuple form.
fn segments(bytes: [u8; 16]) -> [u16; 8] {
    let mut segs = [0u16; 8];
    for (i, seg) in segs.iter_mut().enumerate() {
        *seg = (u16::from(bytes[2 * i]) << 8) | u16::from(bytes[2 * i + 1]);
    }
    segs
}

/// Encode a copied-out sockaddr as the OTP `socket:sockaddr()` map.
fn encode_addr(addr: &SockAddrOwned) -> Term {
    match addr {
        SockAddrOwned::V4 { port, octets } => Term::map_from_pairs(vec![
            (atom("family"), atom("inet")),
            (atom("port"), int(*port as i64)),
            (
                atom("addr"),
                Term::tuple(octets.iter().map(|&b| int(b as i64)).collect()),
            ),
        ]),
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => Term::map_from_pairs(vec![
            (atom("family"), atom("inet6")),
            (atom("port"), int(*port as i64)),
            (
                atom("addr"),
                Term::tuple(segs.iter().map(|&s| int(s as i64)).collect()),
            ),
            (atom("flowinfo"), int(*flowinfo as i64)),
            (atom("scope_id"), int(*scope_id as i64)),
        ]),
        SockAddrOwned::Other => atom("undefined"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_getaddrinfo(
    result: Result<Vec<AddrInfoOwned>, i32>,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> crate::selected_build::BuildResult {
    use crate::selected_build::{error, ok_value};

    let result = match result {
        Ok(infos) => {
            let mut entries = builder.nil()?;
            for info in infos.into_iter().rev() {
                let entry = build_addr_info(builder, info)?;
                entries = builder.cons(entry, entries)?;
            }
            ok_value(builder, entries)?
        }
        Err(code) => error(builder, Atom::known(eai_reason(code)))?,
    };
    builder.select_result(result)
}

/// A direct off-slot call uses the same copied resolver result but installs it
/// through the synchronous selected call owner instead of a trap recipe.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_getaddrinfo_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: Result<Vec<AddrInfoOwned>, i32>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let (tag, value) = match result {
            Ok(infos) => {
                let mut list = builder.nil()?;
                for info in infos.into_iter().rev() {
                    let entry = selected_build_addr_info(builder, info)?;
                    list = builder.cons(entry, list)?;
                }
                ("ok", list)
            }
            Err(code) => ("error", builder.atom(Atom::known(eai_reason(code)))?),
        };
        let tag = builder.atom(Atom::known(tag))?;
        let result = builder.tuple(&[tag, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_addr_info<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    info: AddrInfoOwned,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let addr = selected_build_sockaddr(builder, info.addr)?;
    let family = match info.family {
        libc::AF_INET => builder.atom(Atom::known("inet"))?,
        libc::AF_INET6 => builder.atom(Atom::known("inet6"))?,
        libc::AF_UNSPEC => builder.atom(Atom::known("unspec"))?,
        other => builder.signed_integer(i64::from(other))?,
    };
    let socktype = match info.socktype {
        0 => builder.atom(Atom::known("any"))?,
        libc::SOCK_STREAM => builder.atom(Atom::known("stream"))?,
        libc::SOCK_DGRAM => builder.atom(Atom::known("dgram"))?,
        libc::SOCK_RAW => builder.atom(Atom::known("raw"))?,
        libc::SOCK_SEQPACKET => builder.atom(Atom::known("seqpacket"))?,
        libc::SOCK_RDM => builder.atom(Atom::known("rdm"))?,
        other => builder.signed_integer(i64::from(other))?,
    };
    let protocol = match info.protocol {
        0 => builder.atom(Atom::known("ip"))?,
        6 => builder.atom(Atom::known("tcp"))?,
        17 => builder.atom(Atom::known("udp"))?,
        132 => builder.atom(Atom::known("sctp"))?,
        other => builder.signed_integer(i64::from(other))?,
    };
    builder.ordered_atom_map(&[
        (Atom::known("addr"), addr),
        (Atom::known("family"), family),
        (Atom::known("protocol"), protocol),
        (Atom::known("socktype"), socktype),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_build_sockaddr<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    address: SockAddrOwned,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match address {
        SockAddrOwned::V4 { port, octets } => {
            let [a, b, c, d] = octets;
            let fields = [
                builder.small(i64::from(a))?,
                builder.small(i64::from(b))?,
                builder.small(i64::from(c))?,
                builder.small(i64::from(d))?,
            ];
            let addr = builder.tuple(&fields)?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(port))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => {
            let [a, b, c, d, e, f, g, h] = segs;
            let fields = [
                builder.small(i64::from(a))?,
                builder.small(i64::from(b))?,
                builder.small(i64::from(c))?,
                builder.small(i64::from(d))?,
                builder.small(i64::from(e))?,
                builder.small(i64::from(f))?,
                builder.small(i64::from(g))?,
                builder.small(i64::from(h))?,
            ];
            let addr = builder.tuple(&fields)?;
            let family = builder.atom(Atom::known("inet6"))?;
            let flowinfo = builder.signed_integer(i64::from(flowinfo))?;
            let port = builder.small(i64::from(port))?;
            let scope_id = builder.signed_integer(i64::from(scope_id))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("flowinfo"), flowinfo),
                (Atom::known("port"), port),
                (Atom::known("scope_id"), scope_id),
            ])
        }
        SockAddrOwned::Other => builder.atom(Atom::known("undefined")),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_addr_info<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    info: AddrInfoOwned,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let addr = build_sockaddr(builder, info.addr)?;
    let family = build_family(builder, info.family)?;
    let protocol = build_protocol(builder, info.protocol)?;
    let socktype = build_socktype(builder, info.socktype)?;
    builder.ordered_atom_map(&[
        (Atom::known("addr"), addr),
        (Atom::known("family"), family),
        (Atom::known("protocol"), protocol),
        (Atom::known("socktype"), socktype),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_family<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    family: i32,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match family {
        libc::AF_INET => builder.atom(Atom::known("inet")),
        libc::AF_INET6 => builder.atom(Atom::known("inet6")),
        libc::AF_UNSPEC => builder.atom(Atom::known("unspec")),
        _ => builder.signed_integer(i64::from(family)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_socktype<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    socktype: i32,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match socktype {
        0 => builder.atom(Atom::known("any")),
        libc::SOCK_STREAM => builder.atom(Atom::known("stream")),
        libc::SOCK_DGRAM => builder.atom(Atom::known("dgram")),
        libc::SOCK_RAW => builder.atom(Atom::known("raw")),
        libc::SOCK_SEQPACKET => builder.atom(Atom::known("seqpacket")),
        libc::SOCK_RDM => builder.atom(Atom::known("rdm")),
        _ => builder.signed_integer(i64::from(socktype)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_protocol<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    protocol: i32,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match protocol {
        0 => builder.atom(Atom::known("ip")),
        6 => builder.atom(Atom::known("tcp")),
        17 => builder.atom(Atom::known("udp")),
        132 => builder.atom(Atom::known("sctp")),
        _ => builder.signed_integer(i64::from(protocol)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_sockaddr<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    address: SockAddrOwned,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    use crate::selected_build::tuple;

    match address {
        SockAddrOwned::V4 { port, octets } => {
            let mut octet_terms = Vec::with_capacity(octets.len());
            for octet in octets {
                octet_terms.push(builder.small(i64::from(octet))?);
            }
            let addr = tuple(builder, &octet_terms)?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(port))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        SockAddrOwned::V6 {
            port,
            segs,
            flowinfo,
            scope_id,
        } => {
            let mut segment_terms = Vec::with_capacity(segs.len());
            for segment in segs {
                segment_terms.push(builder.small(i64::from(segment))?);
            }
            let addr = tuple(builder, &segment_terms)?;
            let family = builder.atom(Atom::known("inet6"))?;
            let flowinfo = builder.unsigned_integer(u64::from(flowinfo))?;
            let port = builder.small(i64::from(port))?;
            let scope_id = builder.unsigned_integer(u64::from(scope_id))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("flowinfo"), flowinfo),
                (Atom::known("port"), port),
                (Atom::known("scope_id"), scope_id),
            ])
        }
        SockAddrOwned::Other => builder.atom(Atom::known("undefined")),
    }
}

/// Map an `EAI_*` return code to the atom `prim_net_nif.c enet_getaddrinfo`
/// produces (`esock_make_error`).
fn eai_reason(code: i32) -> &'static str {
    // glibc exposes EAI_ADDRFAMILY under GNU feature flags, while the Rust
    // libc crate deliberately omits that non-POSIX constant on Linux. OTP's
    // configure sees it and maps it separately from EAI_FAMILY.
    #[cfg(any(target_os = "linux", target_os = "hurd", target_os = "redox"))]
    if code == -9 {
        return "eaddrfamily";
    }
    #[cfg(target_os = "android")]
    if code == 1 {
        return "eaddrfamily";
    }
    match code {
        libc::EAI_AGAIN => "eagain",
        libc::EAI_BADFLAGS => "ebadflags",
        libc::EAI_FAIL => "efail",
        libc::EAI_FAMILY => "efamily",
        libc::EAI_MEMORY => "emem",
        libc::EAI_NODATA => "enodata",
        libc::EAI_NONAME => "enoname",
        libc::EAI_SERVICE => "eservice",
        libc::EAI_SOCKTYPE => "esocktype",
        libc::EAI_SYSTEM => "esystem",
        _ => "einval",
    }
}

// ---------------------------------------------------------------------------
// prim_net:getservbyname/2, getservbyport/2
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_service_list_guard(args: BifArgs<'_>, ordinal: usize) -> Result<bool, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Nil | LexicalTermClass::ListCell)) => Ok(true),
        Ok(Ok(_)) => Ok(false),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_service_cstring(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<CString>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| selected_cstring(value, 255)) {
        Ok(SelectedCString::Name(name)) => Ok(Some(name)),
        Ok(SelectedCString::Einval) => Ok(None),
        Ok(SelectedCString::FunctionClause) => Err(ExceptionSpec::FunctionClause),
        Ok(SelectedCString::SystemLimit)
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(SelectedCString::Corrupt) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_service_port(args: BifArgs<'_>) -> Result<Option<u32>, ExceptionSpec> {
    let magnitude = match args.with_term_ref(0, |value| value.integer_sign_magnitude()) {
        Ok(Ok(value)) => value,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    match magnitude {
        TermIntegerSignMagnitude::Nonnegative(value) if value <= u64::from(u32::MAX) => {
            Ok(Some(value as u32))
        }
        TermIntegerSignMagnitude::Nonnegative(_)
        | TermIntegerSignMagnitude::Negative(_)
        | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow => Ok(None),
        TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger => {
            Err(ExceptionSpec::FunctionClause)
        }
    }
}

/// `prim_net:getservbyname(Name, Protocol) -> {ok, PortNumber} | {error, einval}`
///
/// `Name` and `Protocol` are `string()`s (`net.erl` `atom_to_list`es the
/// protocol before calling here); `Protocol == "any"` maps to a NULL protocol.
/// A miss is `{error, einval}` (OTP's `srv == NULL` branch).
///
/// OTP: `prim_net_nif.c enet_getservbyname` (`getservbyname(3)`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "getservbyname", arity = 2, cost = 5)]
pub fn bif_pn_getservbyname_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name_list = match selected_service_list_guard(args, 0) {
        Ok(value) => value,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let proto_list = match selected_service_list_guard(args, 1) {
        Ok(value) => value,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    if !name_list || !proto_list {
        return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
    }
    let name = match selected_service_cstring(args, 0) {
        Ok(Some(value)) => value,
        Ok(None) => return selected_if_terminal(call, args, SelectedIfResult::Error("einval")),
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let proto = match selected_service_cstring(args, 1) {
        Ok(Some(value)) => value,
        Ok(None) => return selected_if_terminal(call, args, SelectedIfResult::Error("einval")),
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let proto_ptr = if proto.as_bytes() == b"any" {
        std::ptr::null()
    } else {
        proto.as_ptr()
    };
    match getservbyname_lookup(name.as_ptr(), proto_ptr) {
        Some(port) => selected_if_terminal(call, args, SelectedIfResult::Index(u32::from(port))),
        None => selected_if_terminal(call, args, SelectedIfResult::Error("einval")),
    }
}

/// `prim_net:getservbyport(PortNumber, Protocol) -> {ok, Name} | {error, einval}`
///
/// `PortNumber` is an unsigned-C-integer-shaped host-order integer; the NIF
/// truncates it to 16 bits through `htons` before the `/etc/services` lookup.
/// `Protocol == "any"` maps to NULL. A miss is `{error, einval}`. Non-integer
/// ports and non-list protocols fail the Erlang wrapper clause.
///
/// OTP: `prim_net_nif.c enet_getservbyport` (`getservbyport(3)`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "getservbyport", arity = 2, cost = 5)]
pub fn bif_pn_getservbyport_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match selected_service_port(args) {
        Ok(port) => port,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let proto_list = match selected_service_list_guard(args, 1) {
        Ok(value) => value,
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    if !proto_list {
        return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
    }
    let Some(port) = port else {
        return selected_if_terminal(call, args, SelectedIfResult::Error("einval"));
    };
    let proto = match selected_service_cstring(args, 1) {
        Ok(Some(value)) => value,
        Ok(None) => return selected_if_terminal(call, args, SelectedIfResult::Error("einval")),
        Err(exception) => return selected_hostname_raise(call, exception),
    };
    let proto_ptr = if proto.as_bytes() == b"any" {
        std::ptr::null()
    } else {
        proto.as_ptr()
    };
    match getservbyport_lookup((port as u16).to_be() as libc::c_int, proto_ptr) {
        ServiceNameLookup::Name(name) => {
            selected_if_terminal(call, args, SelectedIfResult::Bytes(name))
        }
        ServiceNameLookup::Missing => {
            selected_if_terminal(call, args, SelectedIfResult::Error("einval"))
        }
        ServiceNameLookup::SystemLimit => selected_hostname_raise(call, ExceptionSpec::SystemLimit),
    }
}

/// Serializes the non-reentrant `getservbyname` / `getservbyport`, which share
/// a static `servent` buffer. The lock is held across the read *and* the copy
/// of the returned fields so a concurrent scheduler thread cannot overwrite the
/// buffer mid-copy. (glibc ships `getservby*_r`, but the `libc` crate does not
/// expose them, so the locked non-reentrant form is the safe portable path.)
fn servent_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// `getservbyname(3)` wrapper: returns the host-order port on a hit.
///
/// # Safety
/// `name`/`proto` are valid NUL-terminated C strings (or NULL for `proto`).
fn getservbyname_lookup(name: *const libc::c_char, proto: *const libc::c_char) -> Option<u16> {
    let _guard = servent_lock().lock().expect("servent lock");
    // SAFETY: `name`/`proto` outlive the call; the lock serializes the shared
    // static `servent` buffer across threads. `s_port` is read before the guard
    // drops, so no other thread can clobber it first.
    let srv = unsafe { libc::getservbyname(name, proto) };
    if srv.is_null() {
        return None;
    }
    // `s_port` is in network byte order.
    let port = unsafe { (*srv).s_port };
    Some(u16::from_be(port as u16))
}

/// `getservbyport(3)` wrapper: copies the service name under the static-buffer
/// lock before a selected destination build can begin.
///
/// # Safety
/// `proto` is a valid NUL-terminated C string or NULL; `port` is in network
/// byte order.
#[cfg(feature = "term-heap-kernel-migration")]
enum ServiceNameLookup {
    Name(Vec<u8>),
    Missing,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn getservbyport_lookup(port: libc::c_int, proto: *const libc::c_char) -> ServiceNameLookup {
    let _guard = servent_lock().lock().expect("servent lock");
    // SAFETY: `proto` outlives the call; the lock serializes the shared static
    // `servent` buffer. The name is copied into owned bytes before the
    // guard drops, so the static buffer cannot be clobbered mid-copy.
    let srv = unsafe { libc::getservbyport(port, proto) };
    if srv.is_null() {
        return ServiceNameLookup::Missing;
    }
    // SAFETY: on a hit `s_name` is a NUL-terminated C string in the static
    // buffer, valid while the lock is held.
    let name = unsafe { std::ffi::CStr::from_ptr((*srv).s_name) }.to_bytes();
    let mut copied = Vec::new();
    if copied.try_reserve_exact(name.len()).is_err() {
        return ServiceNameLookup::SystemLimit;
    }
    copied.extend_from_slice(name);
    ServiceNameLookup::Name(copied)
}

// ---------------------------------------------------------------------------
// prim_net:if_name2index/1, if_index2name/1, if_names/0
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedCString {
    Name(CString),
    Einval,
    FunctionClause,
    SystemLimit,
    Corrupt,
}

/// `prim_net.erl` first guards `is_list/1`; the NIF then copies a bounded
/// Latin-1 charlist into its interface or service C buffer.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_cstring(value: TermRef<'_>, capacity: usize) -> SelectedCString {
    match value.class() {
        Ok(LexicalTermClass::Nil | LexicalTermClass::ListCell) => {}
        Ok(_) => return SelectedCString::FunctionClause,
        Err(RegionSetTermProjectionRejection::Allocation) => {
            return SelectedCString::SystemLimit;
        }
        Err(_) => return SelectedCString::Corrupt,
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(capacity).is_err() {
        return SelectedCString::SystemLimit;
    }
    let mut invalid = false;
    let end = value.visit_list(usize::MAX, |item| {
        let TermRefListItem::Element(element) = item else {
            invalid = true;
            return false;
        };
        match element.as_small() {
            Some(byte @ 0..=255) if bytes.len() < capacity => {
                bytes.push(byte as u8);
                true
            }
            _ => {
                invalid = true;
                false
            }
        }
    });
    if invalid {
        return SelectedCString::Einval;
    }
    match end {
        Ok(TermRefListVisit::Proper { .. }) => CString::new(bytes)
            .map(SelectedCString::Name)
            .unwrap_or(SelectedCString::Einval),
        Ok(TermRefListVisit::Improper { .. } | TermRefListVisit::Stopped { .. }) => {
            SelectedCString::Einval
        }
        Ok(TermRefListVisit::Limit { .. } | TermRefListVisit::Cycle { .. }) => {
            SelectedCString::Corrupt
        }
        Err(RegionSetTermProjectionRejection::Allocation) => SelectedCString::SystemLimit,
        Err(_) => SelectedCString::Corrupt,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedIfResult {
    Index(u32),
    Name([u8; libc::IF_NAMESIZE + 1], usize),
    Bytes(Vec<u8>),
    Names(Vec<(u32, Vec<u8>)>),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_if_charlist<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut chars = builder.nil()?;
    for byte in bytes.iter().rev().copied() {
        let head = builder.small(i64::from(byte))?;
        chars = builder.cons(head, chars)?;
    }
    Ok(chars)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_if_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    outcome: SelectedIfResult,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let (tag, value) = match outcome {
            SelectedIfResult::Index(index) => (Atom::known("ok"), builder.small(i64::from(index))?),
            SelectedIfResult::Name(bytes, length) => (
                Atom::known("ok"),
                selected_if_charlist(builder, &bytes[..length])?,
            ),
            SelectedIfResult::Bytes(bytes) => {
                (Atom::known("ok"), selected_if_charlist(builder, &bytes)?)
            }
            SelectedIfResult::Names(entries) => {
                let mut list = builder.nil()?;
                for (index, name) in entries.into_iter().rev() {
                    let index = builder.small(i64::from(index))?;
                    let name = selected_if_charlist(builder, &name)?;
                    let pair = builder.tuple(&[index, name])?;
                    list = builder.cons(pair, list)?;
                }
                (Atom::known("ok"), list)
            }
            SelectedIfResult::Error(reason) => {
                (Atom::known("error"), builder.atom(Atom::known(reason))?)
            }
        };
        let tag = builder.atom(tag)?;
        let result = builder.tuple(&[tag, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

/// `prim_net:if_name2index(Name) -> {ok, Index} | {error, Reason}`
///
/// OTP: `prim_net_nif.c enet_if_name2index` (`if_nametoindex(3)`); a `0` return
/// maps `errno` to an atom (an unknown interface is `enodev`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "if_name2index", arity = 1, cost = 5)]
pub fn bif_pn_if_name2index_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match args.with_term_ref(0, |value| selected_cstring(value, libc::IF_NAMESIZE)) {
        Ok(SelectedCString::Name(name)) => name,
        Ok(SelectedCString::Einval) => {
            return selected_if_terminal(call, args, SelectedIfResult::Error("einval"));
        }
        Ok(SelectedCString::FunctionClause) => {
            return selected_hostname_raise(call, ExceptionSpec::FunctionClause);
        }
        Ok(SelectedCString::SystemLimit)
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(SelectedCString::Corrupt) | Err(_) => {
            return selected_hostname_raise(call, ExceptionSpec::RustPanic);
        }
    };
    // SAFETY: `name` is a valid NUL-terminated C string that outlives the call.
    let idx = unsafe { libc::if_nametoindex(name.as_ptr()) };
    if idx == 0 {
        // SAFETY: reading the thread-local errno is always sound.
        selected_if_terminal(
            call,
            args,
            SelectedIfResult::Error(errno_name(unsafe { *libc::__errno_location() })),
        )
    } else {
        selected_if_terminal(call, args, SelectedIfResult::Index(idx))
    }
}

/// `prim_net:if_index2name(Index) -> {ok, Name} | {error, enxio}`
///
/// OTP: `prim_net_nif.c enet_if_index2name` (`if_indextoname(3)`); a NULL
/// return is `{error, enxio}`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "if_index2name", arity = 1, cost = 5)]
pub fn bif_pn_if_index2name_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let index = match args.with_term_ref(0, |value| {
        value.class().map(|class| (class, value.as_small()))
    }) {
        Ok(Ok(index)) => index,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_hostname_raise(call, ExceptionSpec::RustPanic),
    };
    let idx = match index {
        (LexicalTermClass::Integer, Some(n)) if (0..=u32::MAX as i64).contains(&n) => n as u32,
        (LexicalTermClass::Integer, _) => {
            return selected_hostname_raise(call, ExceptionSpec::Badarg);
        }
        _ => return selected_hostname_raise(call, ExceptionSpec::FunctionClause),
    };
    let mut buf = [0u8; libc::IF_NAMESIZE + 1];
    // SAFETY: `if_indextoname` writes at most IF_NAMESIZE bytes plus a NUL into
    // `buf`, returning `buf.as_mut_ptr()` on success or NULL on failure.
    let ret = unsafe { libc::if_indextoname(idx, buf.as_mut_ptr() as *mut libc::c_char) };
    if ret.is_null() {
        return selected_if_terminal(call, args, SelectedIfResult::Error("enxio"));
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    selected_if_terminal(call, args, SelectedIfResult::Name(buf, nul))
}

/// `prim_net:if_names() -> {ok, [{Index, Name}]} | {error, Reason}`
///
/// OTP: `prim_net_nif.c enet_if_names` (`if_nameindex(3)`), iterated in list
/// order until the `{0, NULL}` sentinel.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_net", name = "if_names", arity = 0, cost = 10)]
pub fn bif_pn_if_names_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_if_names_host() {
        SelectedIfNamesHost::Names(entries) => {
            selected_if_terminal(call, args, SelectedIfResult::Names(entries))
        }
        SelectedIfNamesHost::Error(reason) => {
            selected_if_terminal(call, args, SelectedIfResult::Error(reason))
        }
        SelectedIfNamesHost::SystemLimit => {
            selected_hostname_raise(call, ExceptionSpec::SystemLimit)
        }
        SelectedIfNamesHost::Corrupt => selected_hostname_raise(call, ExceptionSpec::RustPanic),
    }
}

/// The host allocation is released on every successful, rejected, or panicking
/// path. Only copied index and name bytes reach the selected result builder.
#[cfg(feature = "term-heap-kernel-migration")]
struct IfNameIndexArray(*mut libc::if_nameindex);

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for IfNameIndexArray {
    fn drop(&mut self) {
        // SAFETY: this is the non-null array returned by `if_nameindex`, owned
        // exactly once by this guard and never freed before the guard drops.
        unsafe { libc::if_freenameindex(self.0) };
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedIfNamesHost {
    Names(Vec<(u32, Vec<u8>)>),
    Error(&'static str),
    SystemLimit,
    Corrupt,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_if_names_host() -> SelectedIfNamesHost {
    // SAFETY: `if_nameindex` allocates a NUL-sentinel-terminated array which we
    // retain in `IfNameIndexArray` until all host fields have been copied.
    let head = unsafe { libc::if_nameindex() };
    if head.is_null() {
        // SAFETY: reading the thread-local errno is always sound.
        return SelectedIfNamesHost::Error(errno_name(unsafe { *libc::__errno_location() }));
    }
    let owner = IfNameIndexArray(head);
    let mut entries = Vec::new();
    let mut i = 0isize;
    loop {
        // SAFETY: `head` points at an array terminated by an entry whose
        // `if_index == 0` and `if_name == NULL`; we stop at that sentinel.
        let e = unsafe { &*owner.0.offset(i) };
        if e.if_index == 0 && e.if_name.is_null() {
            break;
        }
        if e.if_name.is_null() {
            return SelectedIfNamesHost::Corrupt;
        }
        // SAFETY: a non-sentinel entry's `if_name` is a NUL-terminated C string.
        let name = unsafe { std::ffi::CStr::from_ptr(e.if_name) }.to_bytes();
        let mut copied_name = Vec::new();
        if copied_name.try_reserve_exact(name.len()).is_err() || entries.try_reserve(1).is_err() {
            return SelectedIfNamesHost::SystemLimit;
        }
        copied_name.extend_from_slice(name);
        entries.push((e.if_index, copied_name));
        let Some(next) = i.checked_add(1) else {
            return SelectedIfNamesHost::SystemLimit;
        };
        i = next;
    }
    drop(owner);
    SelectedIfNamesHost::Names(entries)
}

// ---------------------------------------------------------------------------
// prim_net:getifaddrs/1
// ---------------------------------------------------------------------------

/// `prim_net:getifaddrs(Extra) -> {ok, [ifaddrs()]} | {error, Reason}`
///
/// `net.erl` calls this with a `#{}` filter map (the family/flags filtering
/// runs in `net.erl`'s `do_getifaddrs`, over the raw list we return), so the
/// `Extra` argument is ignored here (DREAM does not implement Linux network
/// namespaces / `netns`). Each `getifaddrs(3)` node becomes one map entry --
/// unlike `inet:getifaddrs/0`, entries are NOT grouped by interface name.
///
/// Entry shape (`prim_net_nif.c encode_ifaddrs` / `make_ifaddrs`):
/// `#{name := string(), flags := [flag()], addr => sockaddr(),
///    netmask => sockaddr(), broadaddr | dstaddr => sockaddr()}` -- `addr` /
/// `netmask` / the broadcast-or-dest key are omitted when the kernel supplies
/// no sockaddr. The sockaddr for an `AF_PACKET` node is the link-layer map
/// (`family => packet`, `protocol`, `ifindex`, `hatype`, `pkttype`, `addr`).
///
/// OTP: `prim_net.erl getifaddrs/1` -> `nif_getifaddrs/1`.
#[dreamvm_bif_macro::bif(module = "prim_net", name = "getifaddrs", arity = 1, cost = 30)]
pub fn bif_pn_getifaddrs_1(_extra: Term) -> Result<Term, Exception> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a heap-allocated linked list into `head` and
    // returns 0 on success; freed via `freeifaddrs` before returning.
    let rc = unsafe { libc::getifaddrs(&mut head) };
    if rc != 0 {
        // SAFETY: reading the thread-local errno is always sound.
        return Ok(errno_atom(unsafe { *libc::__errno_location() }));
    }

    let mut entries = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node from the `getifaddrs` list, valid
        // until `freeifaddrs`. Field reads stay within the node and the
        // sockaddr structs it points at.
        let entry = unsafe { &*cur };
        entries.push(unsafe { encode_ifaddr_entry(entry) });
        cur = entry.ifa_next;
    }

    // SAFETY: `head` is the list `getifaddrs` returned, not yet freed.
    unsafe { libc::freeifaddrs(head) };
    Ok(ok_tuple(list_from(entries)))
}

/// Encode one `getifaddrs(3)` node into the `prim_net` ifaddrs map.
///
/// # Safety
/// `entry` must be a valid `ifaddrs` node whose pointers are live.
unsafe fn encode_ifaddr_entry(entry: &libc::ifaddrs) -> Term {
    let name = if entry.ifa_name.is_null() {
        String::new()
    } else {
        // SAFETY: `ifa_name` is a NUL-terminated C string owned by the node.
        unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }
            .to_string_lossy()
            .into_owned()
    };

    let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(5);
    pairs.push((atom("name"), charlist(&name)));
    pairs.push((atom("flags"), encode_ifaddr_flags(entry.ifa_flags)));

    if !entry.ifa_addr.is_null()
        && let Some(addr) = unsafe { encode_if_sockaddr(entry.ifa_addr) }
    {
        pairs.push((atom("addr"), addr));
    }
    if !entry.ifa_netmask.is_null()
        && let Some(mask) = unsafe { encode_if_sockaddr(entry.ifa_netmask) }
    {
        pairs.push((atom("netmask"), mask));
    }
    // `ifa_ifu` is a union: dstaddr for point-to-point, broadaddr for broadcast
    // (mutually exclusive -- OTP `encode_ifaddrs` gates on the flag).
    let flags = entry.ifa_flags as i32;
    if !entry.ifa_ifu.is_null() {
        if flags & libc::IFF_POINTOPOINT != 0 {
            if let Some(dst) = unsafe { encode_if_sockaddr(entry.ifa_ifu) } {
                pairs.push((atom("dstaddr"), dst));
            }
        } else if flags & libc::IFF_BROADCAST != 0
            && let Some(brd) = unsafe { encode_if_sockaddr(entry.ifa_ifu) }
        {
            pairs.push((atom("broadaddr"), brd));
        }
    }

    Term::map_from_pairs(pairs)
}

/// Decode `ifa_flags` into `prim_net`'s flag atom list, in OTP's
/// `encode_ifaddrs_flags` order. Uses the *real* `IFF_RUNNING` (unlike
/// `inet:getifaddrs`, which emulates it from `IFF_UP`).
fn encode_ifaddr_flags(ifa_flags: libc::c_uint) -> Term {
    let f = ifa_flags as libc::c_int;
    let mut out = Vec::new();
    let mut push = |bit: libc::c_int, name: &str| {
        if f & bit != 0 {
            out.push(atom(name));
        }
    };
    push(libc::IFF_UP, "up");
    push(libc::IFF_BROADCAST, "broadcast");
    push(libc::IFF_DEBUG, "debug");
    push(libc::IFF_LOOPBACK, "loopback");
    push(libc::IFF_POINTOPOINT, "pointopoint");
    push(libc::IFF_NOTRAILERS, "notrailers");
    push(libc::IFF_RUNNING, "running");
    push(libc::IFF_NOARP, "noarp");
    push(libc::IFF_PROMISC, "promisc");
    push(libc::IFF_MASTER, "master");
    push(libc::IFF_SLAVE, "slave");
    push(libc::IFF_MULTICAST, "multicast");
    push(libc::IFF_PORTSEL, "portsel");
    push(libc::IFF_AUTOMEDIA, "automedia");
    push(libc::IFF_DYNAMIC, "dynamic");
    list_from(out)
}

/// Encode an interface sockaddr (inet / inet6 / packet) as the `prim_net`
/// sockaddr map. Returns `None` for a NULL pointer or an `AF_UNSPEC` /
/// unhandled family (OTP omits the key -- `make_ifaddrs` drops `undefined`).
///
/// # Safety
/// `sa` must be a valid, non-null sockaddr pointer.
unsafe fn encode_if_sockaddr(sa: *const libc::sockaddr) -> Option<Term> {
    let family = unsafe { (*sa).sa_family } as i32;
    match family {
        libc::AF_INET | libc::AF_INET6 => match unsafe { read_sockaddr(sa) } {
            SockAddrOwned::Other => None,
            owned => Some(encode_addr(&owned)),
        },
        libc::AF_PACKET => Some(unsafe { encode_packet_sockaddr(sa) }),
        _ => None,
    }
}

/// Encode an `AF_PACKET` (`sockaddr_ll`) link-layer address as OTP's
/// packet-family sockaddr map (`socket_util.c esock_encode_sockaddr_ll`).
///
/// # Safety
/// `sa` must point at a valid `sockaddr_ll`.
unsafe fn encode_packet_sockaddr(sa: *const libc::sockaddr) -> Term {
    let sll = sa as *const libc::sockaddr_ll;
    let sll = unsafe { &*sll };
    let halen = sll.sll_halen as usize;
    let n = halen.min(sll.sll_addr.len());
    let addr_bin = Term::binary(sll.sll_addr[..n].to_vec());
    Term::map_from_pairs(vec![
        (atom("family"), atom("packet")),
        // `sll_protocol` is network byte order; OTP `ntohs`es it.
        (atom("protocol"), int(u16::from_be(sll.sll_protocol) as i64)),
        (atom("ifindex"), int(sll.sll_ifindex as i64)),
        (atom("hatype"), hatype_term(sll.sll_hatype)),
        (atom("pkttype"), pkttype_term(sll.sll_pkttype)),
        (atom("addr"), addr_bin),
    ])
}

/// `esock_encode_packet_hatype`: the ARP hardware types OTP names as atoms;
/// anything else stays an integer.
fn hatype_term(hatype: u16) -> Term {
    let name = match hatype {
        libc::ARPHRD_ETHER => "ether",
        libc::ARPHRD_LOOPBACK => "loopback",
        libc::ARPHRD_NETROM => "netrom",
        libc::ARPHRD_IEEE802 => "ieee802",
        libc::ARPHRD_DLCI => "dlci",
        // NB: OTP names `ARPHRD_FRELAY`, which Linux does not define (it has
        // `ARPHRD_FRAD` under a different name), so OTP leaves it as an integer
        // on Linux -- we do the same via the fallback below.
        libc::ARPHRD_IEEE1394 => "ieee1394",
        libc::ARPHRD_NONE => "none",
        libc::ARPHRD_VOID => "void",
        _ => return int(hatype as i64),
    };
    atom(name)
}

/// `esock_encode_packet_pkttype`: the packet types OTP names as atoms; anything
/// else stays an integer.
fn pkttype_term(pkttype: u8) -> Term {
    let name = match pkttype {
        libc::PACKET_HOST => "host",
        libc::PACKET_BROADCAST => "broadcast",
        libc::PACKET_MULTICAST => "multicast",
        libc::PACKET_OTHERHOST => "otherhost",
        libc::PACKET_OUTGOING => "outgoing",
        libc::PACKET_LOOPBACK => "loopback",
        libc::PACKET_USER => "user",
        libc::PACKET_KERNEL => "kernel",
        _ => return int(pkttype as i64),
    };
    atom(name)
}

// ---------------------------------------------------------------------------
// Canonical name lookup (inet_config's Linux domain fallback)
// ---------------------------------------------------------------------------

/// The canonical name `getaddrinfo(3)` reports for `host`, or `None` when the
/// lookup fails or reports no canonical name.
///
/// This is the Rust side of `inet_config:init/0`'s Linux-only recovery step:
///
/// ```erlang
/// case inet_db:res_option(domain) of
///     "" ->
///         case inet:gethostbyname(inet_db:gethostname()) of
///             {ok,#hostent{h_name = []}} -> ok;
///             {ok,#hostent{h_name = HostName}} -> set_hostname({ok,HostName});
///             _ -> ok
///         end;
///     _ -> ok
/// end
/// ```
///
/// `inet:gethostbyname/1` under the default `lookup` of `[native]` resolves
/// through the OS resolver and reports `h_name` as the canonical name, which is
/// what `AI_CANONNAME` returns here. This is the step that gives a domain to
/// the mainstream Linux layout where the kernel hostname is short and the FQDN
/// lives only in `/etc/hosts` (Debian's `127.0.1.1 host.example.com host`), so
/// skipping it would refuse `-name` on hosts where OTP boots it.
///
/// `ai_socktype` is pinned to `SOCK_STREAM` so a host with several service
/// entries yields one node per address rather than one per socket type; only
/// the first node's `ai_canonname` is read, and `getaddrinfo` sets it on the
/// first node alone.
pub(crate) fn canonical_hostname(host: &str) -> Option<String> {
    let host_c = CString::new(host).ok()?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_flags = libc::AI_CANONNAME;
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_STREAM;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `host_c` is a valid NUL-terminated C string that outlives the
    // call, `hints` is a fully-initialised `addrinfo` owned by this frame, and
    // the list allocated into `res` is freed with `freeaddrinfo` below. No
    // pointer escapes: the canonical name is copied into an owned `String`.
    let rc = unsafe { libc::getaddrinfo(host_c.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 || res.is_null() {
        return None;
    }
    // SAFETY: `res` is a non-null node `getaddrinfo` returned, valid until the
    // `freeaddrinfo` below. `ai_canonname` is either NULL or a NUL-terminated
    // string owned by the same allocation, so it is copied out before the free.
    let canonical = unsafe {
        let node = &*res;
        if node.ai_canonname.is_null() {
            None
        } else {
            std::ffi::CStr::from_ptr(node.ai_canonname)
                .to_str()
                .ok()
                .map(str::to_owned)
        }
    };
    // SAFETY: `res` is the head `getaddrinfo` returned and has not been freed.
    unsafe { libc::freeaddrinfo(res) };
    canonical.filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn charlist_of(t: &Term) -> Option<String> {
        crate::tcp::collect_list_bytes_pub(t)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    }

    /// `getifaddrs/1` returns `{ok, [Entry]}` with the loopback interface
    /// present, carrying the `loopback` flag and an inet `127.0.0.1` addr.
    #[test]
    fn getifaddrs_has_loopback_inet() {
        let t = bif_pn_getifaddrs_1_inner(Term::map_from_pairs(vec![])).expect("no exception");
        let list = ok_inner(&t).expect("{ok, List}");
        let entries = list_terms(&list);
        assert!(!entries.is_empty());

        // Find the inet 'lo' entry (family => inet, name => "lo").
        let lo_inet = entries.iter().find(|m| {
            map_get(m, "name").and_then(|n| charlist_of(&n)).as_deref() == Some("lo")
                && map_get(m, "addr")
                    .and_then(|a| map_get(&a, "family"))
                    .and_then(|f| atom_str(&f))
                    .as_deref()
                    == Some("inet")
        });
        let lo = lo_inet.expect("inet loopback entry present");

        // flags list contains 'loopback'.
        let flags = map_get(lo, "flags").expect("flags");
        let flag_atoms: Vec<String> = list_terms(&flags).iter().filter_map(atom_str).collect();
        assert!(
            flag_atoms.iter().any(|f| f == "loopback"),
            "loopback flag expected, got {flag_atoms:?}"
        );

        // addr => #{family => inet, addr => {127,0,0,1}, ...}
        let addr = map_get(lo, "addr").expect("addr");
        let ip = map_get(&addr, "addr").expect("addr tuple");
        match ip.view() {
            ReprView::Tuple(o) => {
                assert_eq!(o.len(), 4);
                assert!(matches!(o[0].view(), ReprView::Int(127)));
                assert!(matches!(o[3].view(), ReprView::Int(1)));
            }
            other => panic!("expected 4-tuple addr, got {other:?}"),
        }
    }

    // --- test helpers ---

    fn atom_str(t: &Term) -> Option<String> {
        match t.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
            _ => None,
        }
    }

    fn ok_inner(t: &Term) -> Option<Term> {
        match t.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]).as_deref() == Some("ok") => {
                Some(e[1].clone())
            }
            _ => None,
        }
    }

    fn is_error(t: &Term, reason: &str) -> bool {
        match t.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]).as_deref() == Some("error") => {
                atom_str(&e[1]).as_deref() == Some(reason)
            }
            _ => false,
        }
    }

    fn map_get(m: &Term, key: &str) -> Option<Term> {
        match m.view() {
            ReprView::Map(sm) => sm
                .iter()
                .find_map(|(k, v)| (atom_str(k).as_deref() == Some(key)).then(|| v.clone())),
            ReprView::HamtMap(hm) => hm
                .iter()
                .find_map(|(k, v)| (atom_str(k).as_deref() == Some(key)).then(|| v.clone())),
            _ => None,
        }
    }

    fn map_keys(m: &Term) -> Vec<String> {
        match m.view() {
            ReprView::Map(map) => map.iter().filter_map(|(key, _)| atom_str(key)).collect(),
            ReprView::HamtMap(map) => map.iter().filter_map(|(key, _)| atom_str(key)).collect(),
            other => panic!("expected map, got {other:?}"),
        }
    }

    fn list_terms(list: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = list.clone();
        while let ReprView::Cons(h, tl) = cur.view() {
            out.push(h.clone());
            cur = tl.clone();
        }
        out
    }

    fn list_pairs(list: &Term) -> Vec<(i64, String)> {
        list_terms(list)
            .iter()
            .filter_map(|t| match t.view() {
                ReprView::Tuple(e) if e.len() == 2 => {
                    let idx = match e[0].view() {
                        ReprView::Int(n) => n,
                        _ => return None,
                    };
                    let name = crate::tcp::collect_list_bytes_pub(&e[1])
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())?;
                    Some((idx, name))
                }
                _ => None,
            })
            .collect()
    }
}
