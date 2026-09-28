//! Resident lexical terminals for TLS socket metadata queries.
//!
//! These BIFs retain only a resource identity while reading the VM-owned TLS
//! registry. Their results are built in the caller's destination heap.

use std::net::{IpAddr, SocketAddr};

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection, ResourceRef};
use erly_symbols::Atom;

use crate::atoms::{atom_badarg, atom_error, atom_ok};
use crate::tls::{lookup_tls_listener, lookup_tls_socket, lookup_tls_socket_any};

fn raise<'call>(call: &mut NativeCall<'call>, exception: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected SSL query leaves the exception terminal available")
}

fn finish<'call>(
    call: &mut NativeCall<'call>,
    result: Result<NativeOutcome<'call>, NativeCallInstallRejection>,
) -> NativeOutcome<'call> {
    match result {
        Ok(outcome) => outcome,
        Err(failure) => {
            let exception = match failure {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            };
            raise(call, exception)
        }
    }
}

fn resource_arg<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    non_resource: ExceptionSpec,
) -> Result<ResourceRef, NativeOutcome<'call>> {
    match args.with_term_ref(0, |value| value.retain_resource()) {
        Ok(Ok(Some(resource))) => Ok(resource),
        Ok(Ok(None)) => Err(raise(call, non_resource)),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(raise(call, ExceptionSpec::SystemLimit))
        }
        Ok(Err(_)) | Err(_) => Err(raise(call, ExceptionSpec::RustPanic)),
    }
}

fn error_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: Atom,
) -> NativeOutcome<'call> {
    let result = call.return_built(args, &[], move |builder| {
        let error = builder.atom(atom_error())?;
        let reason = builder.atom(reason)?;
        let tuple = builder.tuple(&[error, reason])?;
        builder.select(tuple)
    });
    finish(call, result)
}

fn endpoint<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    address: SocketAddr,
) -> NativeOutcome<'call> {
    let result = call.return_built(args, &[], move |builder| {
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        match address.ip() {
            IpAddr::V4(ip) => {
                for octet in ip.octets() {
                    parts.push(builder.small(i64::from(octet))?);
                }
            }
            IpAddr::V6(ip) => {
                for segment in ip.segments() {
                    parts.push(builder.small(i64::from(segment))?);
                }
            }
        }
        let ip = builder.tuple(&parts)?;
        let port = builder.small(i64::from(address.port()))?;
        let endpoint = builder.tuple(&[ip, port])?;
        let ok = builder.atom(atom_ok())?;
        let result = builder.tuple(&[ok, endpoint])?;
        builder.select(result)
    });
    finish(call, result)
}

fn ok_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    let result = call.return_built(args, &[], move |builder| {
        let ok = builder.atom(atom_ok())?;
        let binary = builder.binary(bytes)?;
        let result = builder.tuple(&[ok, binary])?;
        builder.select(result)
    });
    finish(call, result)
}

/// Return the local endpoint for a live TLS listener or socket.
#[dreamvm_bif_macro::bif(module = "ssl", name = "sockname", arity = 1, cost = 3)]
pub fn bif_sockname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match resource_arg(call, args, ExceptionSpec::FunctionClause) {
        Ok(resource) => resource,
        Err(outcome) => return outcome,
    };
    let address = if let Some(listener) = lookup_tls_listener(&resource) {
        match listener.with_value(|state| state.local_addr()) {
            Ok(address) => address,
            Err(_) => return raise(call, ExceptionSpec::Badarg),
        }
    } else if let Some(socket) = lookup_tls_socket_any(&resource) {
        match socket.with_value(|state| state.local_addr()) {
            Ok(address) => address,
            Err(_) => return raise(call, ExceptionSpec::Badarg),
        }
    } else {
        return error_atom(call, args, atom_badarg());
    };
    endpoint(call, args, address)
}

/// Return the peer endpoint for an accepted or connected TLS socket.
#[dreamvm_bif_macro::bif(module = "ssl", name = "peername", arity = 1, cost = 3)]
pub fn bif_peername_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match resource_arg(call, args, ExceptionSpec::FunctionClause) {
        Ok(resource) => resource,
        Err(outcome) => return outcome,
    };
    let Some(socket) = lookup_tls_socket_any(&resource) else {
        if lookup_tls_listener(&resource).is_some() {
            return error_atom(
                call,
                args,
                Atom::from_utf8(b"enotconn").expect("static atom"),
            );
        }
        return raise(call, ExceptionSpec::Badarg);
    };
    match socket.with_value(|state| state.peer_addr()) {
        Ok(address) => endpoint(call, args, address),
        Err(_) => raise(call, ExceptionSpec::Badarg),
    }
}

/// Return the negotiated ALPN binary, or the OTP absence tuple.
#[dreamvm_bif_macro::bif(module = "ssl", name = "negotiated_protocol", arity = 1, cost = 3)]
pub fn bif_negotiated_protocol_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match resource_arg(call, args, ExceptionSpec::FunctionClause) {
        Ok(resource) => resource,
        Err(outcome) => return outcome,
    };
    let Some(socket) = lookup_tls_socket(&resource) else {
        if lookup_tls_listener(&resource).is_some() {
            return raise(call, ExceptionSpec::FunctionClause);
        }
        return raise(call, ExceptionSpec::Badarg);
    };
    match socket.with_value(|state| state.alpn_protocol()) {
        Ok(Some(bytes)) => ok_binary(call, args, bytes),
        Ok(None) => error_atom(
            call,
            args,
            Atom::from_utf8(b"protocol_not_negotiated").expect("static atom"),
        ),
        Err(_) => raise(call, ExceptionSpec::Badarg),
    }
}

/// Return the peer's DER certificate, or `{error, no_peercert}`.
#[dreamvm_bif_macro::bif(module = "ssl", name = "peercert", arity = 1, cost = 3)]
pub fn bif_peercert_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match resource_arg(call, args, ExceptionSpec::FunctionClause) {
        Ok(resource) => resource,
        Err(outcome) => return outcome,
    };
    let Some(socket) = lookup_tls_socket(&resource) else {
        if lookup_tls_listener(&resource).is_some() {
            return error_atom(
                call,
                args,
                Atom::from_utf8(b"enotconn").expect("static atom"),
            );
        }
        return raise(call, ExceptionSpec::Badarg);
    };
    let cert = socket.with_value(
        |state| -> Result<Option<Vec<u8>>, std::collections::TryReserveError> {
            let Some(source) = state.session_info().peer_cert_der.as_ref() else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(source.len())?;
            bytes.extend_from_slice(source);
            Ok(Some(bytes))
        },
    );
    match cert {
        Ok(Ok(Some(bytes))) => ok_binary(call, args, bytes),
        Ok(Ok(None)) => error_atom(
            call,
            args,
            Atom::from_utf8(b"no_peercert").expect("static atom"),
        ),
        Ok(Err(_)) => raise(call, ExceptionSpec::SystemLimit),
        Err(_) => raise(call, ExceptionSpec::Badarg),
    }
}
