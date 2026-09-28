//! Selected SSL registry and lexical capability terminals.
//!
//! The resource registry and owner-exit terminal are shared verbatim with the
//! inverse-gated TLS implementation. Socket-producing BIFs still require a
//! selected lexical admission and off-slot completion boundary.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock as StdRwLock};

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
use dreamvm_resources::{Resource, socket_delivery};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

use crate::atoms::atom_ok;
use crate::resource::{
    TlsListenerCell, TlsListenerState, TlsSocketInner, TlsSocketState, tls_listener_close,
    tls_socket_close,
};

include!("tls_registry.rs");
include!("tls_owner_exit.rs");

/// The rustls provider group order exposed by the selected native query.
const DREAM_GROUPS: &[&str] = &["x25519mlkem768", "x25519", "secp384r1", "secp256r1"];

fn selected_groups_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], |builder| {
        let mut tail = builder.nil()?;
        for name in DREAM_GROUPS.iter().rev() {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
                .expect("the fixed group name is a valid atom");
            let head = builder.atom(atom)?;
            tail = builder.cons(head, tail)?;
        }
        builder.select(tail)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            let exception = match failure {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            };
            call.raise(exception)
                .expect("a rejected group list leaves the exception terminal available")
        }
    }
}

/// Return the exact selected group list advertised by DREAM's TLS provider.
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 0, cost = 3)]
pub fn bif_groups_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_groups_terminal(call, args)
}

/// OTP's `groups(default)` clause delegates to the same supported group list.
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 1, cost = 3)]
pub fn bif_groups_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let valid = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom.as_str() == "default",
        Ok(Ok(None)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected group argument leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected group argument leaves the exception terminal available");
        }
    };
    if !valid {
        return call
            .raise(ExceptionSpec::FunctionClause)
            .expect("a rejected group argument leaves the exception terminal available");
    }
    selected_groups_terminal(call, args)
}

/// Convert a DTLS record or return any tuple beginning with major version 3.
///
/// OTP's `?TLS_1_X(Version)` guard tests only `element(1, Version) == 3`.
/// Thus even `{3}` and `{3, Other, Extra}` return unchanged. The DTLS branch
/// delegates to `dtls_v1:corresponding_tls_version/1`, which has two clauses.
#[dreamvm_bif_macro::bif(module = "ssl", name = "tls_version", arity = 1, cost = 3)]
pub fn bif_tls_version_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    enum Version {
        Original,
        Dtls12,
        Dtls10,
        Invalid,
    }
    let version = match args.with_term_ref(0, |value| {
        let Some(arity) = value.tuple_arity()? else {
            return Ok(Version::Invalid);
        };
        if arity == 0 {
            return Ok(Version::Invalid);
        }
        let major = value
            .with_tuple_element(0, |field| field.as_small())?
            .flatten();
        if major == Some(3) {
            return Ok(Version::Original);
        }
        if major != Some(254) || arity != 2 {
            return Ok(Version::Invalid);
        }
        let minor = value
            .with_tuple_element(1, |field| field.as_small())?
            .flatten();
        Ok(match minor {
            Some(253) => Version::Dtls12,
            Some(255) => Version::Dtls10,
            _ => Version::Invalid,
        })
    }) {
        Ok(Ok(version)) => version,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected TLS version leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected TLS version leaves the exception terminal available");
        }
    };
    match version {
        Version::Original => call.return_argument(args, 0).unwrap_or_else(|_| {
            call.raise(ExceptionSpec::RustPanic)
                .expect("a rejected TLS version leaves the exception terminal available")
        }),
        Version::Dtls12 | Version::Dtls10 => {
            let minor = if matches!(version, Version::Dtls12) {
                3
            } else {
                2
            };
            match call.return_built(args, &[], |builder| {
                let major = builder.small(3)?;
                let minor = builder.small(minor)?;
                let version = builder.tuple(&[major, minor])?;
                builder.select(version)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    let exception = match failure {
                        NativeCallInstallRejection::Allocation
                        | NativeCallInstallRejection::Build(
                            RegionSetTermBuildRejection::Allocation
                            | RegionSetTermBuildRejection::Capacity,
                        ) => ExceptionSpec::SystemLimit,
                        _ => ExceptionSpec::RustPanic,
                    };
                    call.raise(exception)
                        .expect("a rejected TLS version leaves the exception terminal available")
                }
            }
        }
        Version::Invalid => call
            .raise(ExceptionSpec::FunctionClause)
            .expect("a rejected TLS version leaves the exception terminal available"),
    }
}

/// The selected lexical terminal for `ssl:clear_pem_cache/0`.
///
/// DREAM's file-backed TLS setup reparses PEM inputs on each call, so there
/// is no cache state to discard before returning OTP's `ok` atom.
#[dreamvm_bif_macro::bif(module = "ssl", name = "clear_pem_cache", arity = 0, cost = 3)]
pub fn bif_clear_pem_cache_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_atom(args, atom_ok()).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected PEM-cache result leaves the exception terminal available")
    })
}
