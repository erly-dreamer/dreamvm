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

use crate::atoms::{atom_eafnosupport, atom_einval, atom_inet, atom_inet6, atom_nxdomain};
use crate::trap::trap_blocking_build;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall,
    NativeCallInstallRejection, TermIntegerSignMagnitude, TermRef, TermRefListItem,
    TermRefListVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection, TermBuilder,
};

// ---------------------------------------------------------------------------
// inet:getaddr and inet:getaddrs
// ---------------------------------------------------------------------------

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
fn native_ip<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    ip: IpAddr,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let (parts, len) = match ip {
        IpAddr::V4(ip) => {
            let mut parts = [0i64; 8];
            for (index, byte) in ip.octets().into_iter().enumerate() {
                parts[index] = i64::from(byte);
            }
            (parts, 4)
        }
        IpAddr::V6(ip) => (ip.segments().map(i64::from), 8),
    };
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for part in parts.into_iter().take(len) {
        values.push(builder.small(part)?);
    }
    builder.tuple(&values)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_list<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    values: &[NativeBuilt<'build>],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for value in values.iter().rev() {
        list = builder.cons(*value, list)?;
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_error(
    builder: &mut NativeBuild<'_, '_>,
    reason: erly_symbols::Atom,
) -> Result<(), RegionSetTermBuildRejection> {
    let error = builder.atom(erly_symbols::Atom::known("error"))?;
    let reason = builder.atom(reason)?;
    let result = builder.tuple(&[error, reason])?;
    builder.select(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_addrs_result(
    addrs: Option<Vec<IpAddr>>,
    first_only: bool,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(addrs) = addrs.filter(|addrs| !addrs.is_empty()) else {
        return native_error(builder, atom_nxdomain());
    };
    let value = if first_only {
        native_ip(builder, addrs[0])?
    } else {
        let mut values = Vec::new();
        values
            .try_reserve_exact(addrs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for address in addrs {
            values.push(native_ip(builder, address)?);
        }
        native_list(builder, &values)?
    };
    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
    let result = builder.tuple(&[ok, value])?;
    builder.select(result)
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
struct SelectedAddrsResume {
    reply: SelectedAddrsReply,
    first_only: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedAddrsResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { reply, first_only } = *self;
        match reply {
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
                        build_addrs_result(Some(addresses), first_only, builder)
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
    first_only: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        SelectedAddrsReply::SystemLimit => {
            selected_hostname_raise(call, ExceptionSpec::SystemLimit)
        }
        reply => call
            .return_built(args, &[], move |builder| match reply {
                SelectedAddrsReply::Addresses(addresses) => {
                    native_addrs_result(Some(addresses), first_only, builder)
                }
                SelectedAddrsReply::Nxdomain => native_error(builder, atom_nxdomain()),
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
    first_only: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut addresses = Vec::new();
    if addresses.try_reserve_exact(1).is_err() {
        return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
    }
    addresses.push(address);
    selected_addrs_terminal(
        call,
        args,
        SelectedAddrsReply::Addresses(addresses),
        first_only,
    )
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
    call.return_built(args, &[], move |builder| native_error(builder, reason))
        .unwrap_or_else(|failure| {
            selected_hostname_raise(call, selected_hostname_install_exception(failure))
        })
}

/// Both exported timer-bearing entries share OTP's `getaddrs_tm/3` lexical
/// decision. `getaddr_tm/3` selects only the first address in resolver order.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_addrs_bif<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    first_only: bool,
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
            selected_one_address_terminal(call, args, address, first_only)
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
                return selected_one_address_terminal(call, args, address, first_only);
            }
            match trap_io(
                selected_resolve_host(name, want_v6),
                || SelectedAddrsReply::Nxdomain,
                move |reply| Box::new(SelectedAddrsResume { reply, first_only }),
                move || {
                    Box::new(SelectedAddrsResume {
                        reply: SelectedAddrsReply::Nxdomain,
                        first_only,
                    })
                },
            ) {
                Ok(InetTrapAdmission::Immediate(reply)) => {
                    selected_addrs_terminal(call, args, reply, first_only)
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

/// `inet:getaddrs_tm/3` builds the full address list after host resolution.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddrs_tm", arity = 3, cost = 30)]
pub fn bif_getaddrs_tm_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_addrs_bif(call, args, false)
}

/// OTP `inet:getaddr_tm/3` calls `getaddrs_tm/3` and returns the first result.
/// The timer is passed through without a local deadline, as for the list form.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddr_tm", arity = 3, cost = 30)]
pub fn bif_getaddr_tm_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_addrs_bif(call, args, true)
}

/// OTP `inet:getaddr/2` supplies an infinite timeout to `getaddr_tm/3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddr", arity = 2, cost = 30)]
pub fn bif_getaddr_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_addrs_bif(call, args, true)
}

/// OTP `inet:getaddrs/2` supplies an infinite timeout to `getaddrs_tm/3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "getaddrs", arity = 2, cost = 30)]
pub fn bif_getaddrs_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_addrs_bif(call, args, false)
}

// ---------------------------------------------------------------------------
// inet:gethostbyaddr/1,2  (reverse DNS -- the inet_gethost_native path)
// ---------------------------------------------------------------------------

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
        native_reverse_result(name, address, builder)
    })
    .unwrap_or_else(|failure| {
        selected_hostname_raise(call, selected_hostname_install_exception(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_reverse_bif<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    validate_timeout: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // OTP's public arity-2 wrapper calls inet:start_timer/1 before examining
    // the address. The private timer-bearing entry accepts the timer opaquely.
    // The BIF rejects a relative deadline past ERTS_MONOTONIC_END. This
    // pinned-OTP bound is also used by erlang:start_timer/3 in process.rs.
    if validate_timeout {
        const OTP_MONOTONIC_END_MS: u64 = 8_646_911_283_000;
        let remaining = OTP_MONOTONIC_END_MS.saturating_sub(dreamvm_timer::now_ms());
        let timeout = match args.with_term_ref(1, |value| {
            if value
                .as_atom()?
                .is_some_and(|atom| atom.as_str() == "infinity")
            {
                return Ok(true);
            }
            Ok(matches!(
                value.integer_sign_magnitude()?,
                TermIntegerSignMagnitude::Nonnegative(milliseconds)
                    if milliseconds <= remaining
            ))
        }) {
            Ok(Ok(valid)) => valid,
            Ok(Err(RegionSetTermProjectionRejection::Allocation))
            | Err(BifArgAccessRejection::Projection(
                RegionSetTermProjectionRejection::Allocation,
            )) => {
                return selected_hostname_raise(call, ExceptionSpec::SystemLimit);
            }
            Ok(Err(_)) | Err(_) => {
                return selected_hostname_raise(call, ExceptionSpec::RustPanic);
            }
        };
        if !timeout {
            return selected_hostname_raise(call, ExceptionSpec::Badarg);
        }
    }
    let address = match args.with_term_ref(0, selected_reverse_address) {
        Ok(Ok(Some(address))) => address,
        Ok(Ok(None)) => {
            return call
                .return_built(args, &[], |builder| native_error(builder, atom_einval()))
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

/// The exported timer-bearing entry. OTP's arity-3 form is private.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr_tm", arity = 2, cost = 30)]
pub fn bif_gethostbyaddr_tm_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_reverse_bif(call, args, false)
}

/// OTP `inet:gethostbyaddr/1` passes a false timer to the timed entry.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr", arity = 1, cost = 30)]
pub fn bif_gethostbyaddr_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_reverse_bif(call, args, false)
}

/// OTP `inet:gethostbyaddr/2` validates timeout through `start_timer/1` first.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyaddr", arity = 2, cost = 30)]
pub fn bif_gethostbyaddr_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_reverse_bif(call, args, true)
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

#[cfg(feature = "term-heap-kernel-migration")]
fn native_reverse_result(
    name: Option<String>,
    ip: IpAddr,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(name) = name else {
        return native_error(builder, atom_nxdomain());
    };
    let tag = builder.atom(erly_symbols::Atom::known("hostent"))?;
    let mut chars = Vec::new();
    chars
        .try_reserve_exact(name.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for byte in name.bytes() {
        chars.push(builder.small(i64::from(byte))?);
    }
    let name = native_list(builder, &chars)?;
    let aliases = builder.nil()?;
    let address_type = builder.atom(if ip.is_ipv6() {
        atom_inet6()
    } else {
        atom_inet()
    })?;
    let address_length = builder.small(if ip.is_ipv6() { 16 } else { 4 })?;
    let address = native_ip(builder, ip)?;
    let address_list = native_list(builder, &[address])?;
    let hostent = builder.tuple(&[
        tag,
        name,
        aliases,
        address_type,
        address_length,
        address_list,
    ])?;
    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
    let result = builder.tuple(&[ok, hostent])?;
    builder.select(result)
}

/// Resolve the local reverse-lookup subset in OTP order.
///
/// The hosts file wins. If it misses, OTP's final lookup-list clause supplies
/// the machine hostname for loopback addresses. A general PTR query is outside
/// DREAM's current reverse-resolution scope.
fn local_reverse_name(ip: IpAddr) -> Option<String> {
    hosts_file_name_for(ip).or_else(|| ip.is_loopback().then(os_hostname).flatten())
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
    use super::*;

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
