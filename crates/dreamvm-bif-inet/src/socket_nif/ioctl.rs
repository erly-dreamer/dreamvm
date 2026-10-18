//! The `ioctl/2,3,4` BIF wrappers over `crate::socket_ioctl`.

use super::*;

// ---------------------------------------------------------------------------
// prim_socket:ioctl/2,3,4
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum SelectedIoctlRequest {
    Known(&'static str, libc::c_ulong),
    Unsupported,
}

pub(super) fn selected_ioctl_request(
    args: BifArgs<'_>,
    shapes: &[IoctlShape],
) -> Result<SelectedIoctlRequest, ExceptionSpec> {
    // `prim_socket.erl` has already mapped the public request name through
    // its boot-time table. The private NIF accepts only an unsigned long.
    let number = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
            libc::c_ulong::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
        }
        Ok(Ok(_)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    Ok(socket_ioctl::IOCTL_REQUESTS
        .iter()
        .find(|(_, code, shape)| *code == number && shapes.contains(shape))
        .map(|(name, _, _)| SelectedIoctlRequest::Known(name, number))
        .unwrap_or(SelectedIoctlRequest::Unsupported))
}

pub(super) fn selected_ioctl_slot(args: BifArgs<'_>) -> Result<Option<Arc<Slot>>, ExceptionSpec> {
    let Some(registry) = current_prim_socket_registry() else {
        return Ok(None);
    };
    let key = args.with_term_ref(0, |value| {
        value.with_ordinary_ref(|reference| {
            reference.local_parts(&registry.identity_domain)?;
            let ids = reference.ids();
            (ids.len() >= 3).then(|| [ids[0], ids[1], ids[2]])
        })
    });
    match key {
        Ok(Ok(Some(Some(key)))) => Ok(registry.get(&key)),
        Ok(Ok(Some(None) | None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_ioctl_interface_name(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(16)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut rejection = None;
    let visit = value.visit_list(65_536, |item| match item {
        TermRefListItem::Element(element) => {
            let Some(byte) = element.as_small().and_then(|n| u8::try_from(n).ok()) else {
                rejection = Some(ExceptionSpec::Badarg);
                return false;
            };
            if bytes.len() == bytes.capacity() && bytes.try_reserve(1).is_err() {
                rejection = Some(ExceptionSpec::SystemLimit);
                return false;
            }
            bytes.push(byte);
            true
        }
        TermRefListItem::ImproperTail(_) => {
            rejection = Some(ExceptionSpec::Badarg);
            false
        }
    });
    if let Some(rejection) = rejection {
        return Err(rejection);
    }
    match visit {
        Ok(RegionSetListVisit::Proper { .. }) => Ok(bytes),
        Ok(RegionSetListVisit::Limit { .. }) => Err(ExceptionSpec::SystemLimit),
        Ok(
            RegionSetListVisit::Improper { .. }
            | RegionSetListVisit::Cycle { .. }
            | RegionSetListVisit::Stopped { .. },
        ) => Err(ExceptionSpec::Badarg),
        Err(RegionSetTermProjectionRejection::Allocation) => Err(ExceptionSpec::SystemLimit),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_ioctl_fd<T>(
    slot: &Arc<Slot>,
    operation: impl FnOnce(BorrowedFd<'_>) -> io::Result<T>,
    ordinal_operation: impl FnOnce(i32) -> io::Result<T>,
) -> Result<T, &'static str> {
    let state = slot.state.lock().expect("slot");
    if matches!(&*state, SockState::Closed) {
        return Err("closed");
    }
    if let SockState::Nonowning { descriptor, .. } = &*state {
        return ordinal_operation(descriptor.0).map_err(|error| io_reason(&error));
    }
    with_host_socket(&state, |socket| operation(socket.as_fd())).map_err(|error| io_reason(&error))
}

pub(super) fn selected_ioctl_read_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: Result<socket_ioctl::SelectedIoctlRead, &'static str>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let result = match result {
            Ok(value) => socket_ioctl::selected_build_ioctl_read(builder, value)?,
            Err(reason) => {
                let error = builder.atom(Atom::known("error"))?;
                let reason = builder.atom(Atom::known(reason))?;
                builder.tuple(&[error, reason])?
            }
        };
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_ioctl_map(
    args: BifArgs<'_>,
) -> Result<RegionSetBoundedMapProjection, ExceptionSpec> {
    match args.with_term_ref(3, |value| value.bounded_map_pairs(65_536, 8)) {
        Ok(Ok(map)) => Ok(map),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_ioctl_map_value<'a>(
    pairs: &'a [(LexicalBoundedMapField, LexicalBoundedMapField)],
    name: &str,
) -> Option<&'a LexicalBoundedMapField> {
    pairs.iter().find_map(|(key, value)| match key {
        LexicalBoundedMapField::Atom(atom) if atom.as_str() == name => Some(value),
        _ => None,
    })
}

pub(super) fn selected_ioctl_sockaddr(
    pairs: &[(LexicalBoundedMapField, LexicalBoundedMapField)],
) -> Option<[u8; 16]> {
    let family = selected_ioctl_map_value(pairs, "family")?;
    let mut raw = [0_u8; 16];
    let (family_number, native_family) = match family {
        LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
            "inet" => (libc::AF_INET, false),
            "inet6" => (libc::AF_INET6, false),
            "local" => (libc::AF_UNIX, false),
            "unspec" => (libc::AF_UNSPEC, true),
            _ => return None,
        },
        // esock_decode_domain returns the native path for an integer family,
        // even when its number names a known atom-backed family.
        LexicalBoundedMapField::Small(number) => (i32::try_from(*number).ok()?, true),
        _ => return None,
    };
    raw[..2].copy_from_slice(&(family_number as u16).to_ne_bytes());
    match (native_family, family_number) {
        (false, libc::AF_INET) => {
            let LexicalBoundedMapField::Small(port) = selected_ioctl_map_value(pairs, "port")?
            else {
                return None;
            };
            raw[2..4].copy_from_slice(&(i32::try_from(*port).ok()? as u16).to_be_bytes());
            let address = selected_ioctl_map_value(pairs, "addr")?;
            match address {
                LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                    "any" => {}
                    "loopback" => raw[4..8].copy_from_slice(&[127, 0, 0, 1]),
                    "broadcast" => raw[4..8].fill(255),
                    _ => return None,
                },
                LexicalBoundedMapField::SmallTuple(octets) if octets.len() == 4 => {
                    for (destination, octet) in raw[4..8].iter_mut().zip(octets.iter()) {
                        *destination = u8::try_from(*octet).ok()?;
                    }
                }
                _ => return None,
            }
        }
        (false, libc::AF_INET6) => {
            let LexicalBoundedMapField::Small(port) = selected_ioctl_map_value(pairs, "port")?
            else {
                return None;
            };
            raw[2..4].copy_from_slice(&(i32::try_from(*port).ok()? as u16).to_be_bytes());
            let LexicalBoundedMapField::Small(flowinfo) =
                selected_ioctl_map_value(pairs, "flowinfo")?
            else {
                return None;
            };
            raw[4..8].copy_from_slice(&u32::try_from(*flowinfo).ok()?.to_ne_bytes());
            let LexicalBoundedMapField::Small(scope_id) =
                selected_ioctl_map_value(pairs, "scope_id")?
            else {
                return None;
            };
            u32::try_from(*scope_id).ok()?;
            match selected_ioctl_map_value(pairs, "addr")? {
                LexicalBoundedMapField::Atom(atom)
                    if matches!(atom.as_str(), "any" | "loopback") =>
                {
                    // The first half of both addresses is zero. The trailing
                    // loopback byte falls outside Linux ifreq's sockaddr field.
                }
                LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 8 => {
                    for (index, part) in parts.iter().take(4).enumerate() {
                        raw[8 + 2 * index..10 + 2 * index]
                            .copy_from_slice(&u16::try_from(*part).ok()?.to_be_bytes());
                    }
                    if parts
                        .iter()
                        .skip(4)
                        .any(|part| u16::try_from(*part).is_err())
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        (false, libc::AF_UNIX) => {
            let LexicalBoundedMapField::Binary(path) = selected_ioctl_map_value(pairs, "path")?
            else {
                return None;
            };
            if path.len() > 108 || path.is_empty() {
                return None;
            }
            raw[2..2 + path.len().min(14)].copy_from_slice(&path[..path.len().min(14)]);
        }
        _ => {
            let LexicalBoundedMapField::Binary(address) = selected_ioctl_map_value(pairs, "addr")?
            else {
                return None;
            };
            // OTP's ESockAddress union is sockaddr_storage (128 bytes) on
            // Linux, with a two-byte family before sa_data.
            if address.len() > 126 {
                return None;
            }
            raw[2..2 + address.len().min(14)].copy_from_slice(&address[..address.len().min(14)]);
        }
    }
    Some(raw)
}

// The loaded OTP encoder forwards its structured error as the flags argument.
// Return that exact argument instead of decoding it as a map, which crashes
// pinned OTP. Other malformed private arguments keep their existing rejection.
pub(super) fn selected_ioctl_encoded_flag_error(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    fn tagged(value: TermRef<'_>, tags: &[&str]) -> Result<bool, RegionSetTermProjectionRejection> {
        if value.tuple_arity()? != Some(2) {
            return Ok(false);
        }
        let Some(tag) = value.with_tuple_element(0, |field| field.as_atom())? else {
            return Ok(false);
        };
        if tag?.is_none_or(|tag| tag.as_str() != tags[0]) {
            return Ok(false);
        }
        if tags.len() == 1 {
            return Ok(true);
        }
        value
            .with_tuple_element(1, |field| tagged(field, &tags[1..]))?
            .unwrap_or(Ok(false))
    }
    match args.with_term_ref(3, |value| {
        tagged(value, &["error", "invalid", "ioctl_flag"])
    }) {
        Ok(Ok(error)) => Ok(error),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_ioctl_flag_changes(
    args: BifArgs<'_>,
) -> Result<Vec<(i32, bool)>, ExceptionSpec> {
    let RegionSetBoundedMapProjection::Pairs(mut pairs) = selected_ioctl_map(args)? else {
        return Err(ExceptionSpec::Badarg);
    };
    // OTP's map iterator visits keys in term order. Flag masks can overlap,
    // so applying them in insertion or HAMT order would change the result.
    pairs.sort_by_key(|(key, _)| match key {
        LexicalBoundedMapField::Small(number) => *number,
        _ => i64::MIN,
    });
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(pairs.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for (key, value) in pairs {
        let LexicalBoundedMapField::Small(mask) = key else {
            return Err(ExceptionSpec::Badarg);
        };
        let mask = i32::try_from(mask).map_err(|_| ExceptionSpec::Badarg)?;
        changes.push((
            mask,
            matches!(value, LexicalBoundedMapField::Atom(atom) if atom.as_str() == "true"),
        ));
    }
    Ok(changes)
}

pub(super) enum SelectedIoctlWriteResult {
    Ok,
    Error(&'static str),
    Invalid(&'static str),
}

pub(super) fn selected_ioctl_write_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: SelectedIoctlWriteResult,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let result = match result {
            SelectedIoctlWriteResult::Ok => builder.atom(Atom::known("ok"))?,
            SelectedIoctlWriteResult::Error(reason) => {
                let error = builder.atom(Atom::known("error"))?;
                let reason = builder.atom(Atom::known(reason))?;
                builder.tuple(&[error, reason])?
            }
            SelectedIoctlWriteResult::Invalid(kind) => {
                let error = builder.atom(Atom::known("error"))?;
                let invalid = builder.atom(Atom::known("invalid"))?;
                let kind = builder.atom(Atom::known(kind))?;
                let detail = builder.tuple(&[invalid, kind])?;
                builder.tuple(&[error, detail])?
            }
        };
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 2, cost = 10)]
pub fn bif_ps_nif_ioctl_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Nullary]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => return selected_ioctl_read_terminal(call, args, Err("closed")),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_read_terminal(call, args, Err("enotsup"));
        }
    };
    let result = selected_ioctl_fd(
        &slot,
        |fd| socket_ioctl::selected_ioctl_nullary(fd, name, code),
        |fd| socket_ioctl::selected_ioctl_nullary_ordinal(fd, name, code),
    );
    selected_ioctl_read_terminal(call, args, result)
}

#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 3, cost = 10)]
pub fn bif_ps_nif_ioctl_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Index, IoctlShape::Name]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => return selected_ioctl_read_terminal(call, args, Err("closed")),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_read_terminal(call, args, Err("enotsup"));
        }
    };
    let result = if name == "gifname" {
        let index = match args.with_term_ref(2, |value| value.as_small()) {
            Ok(Some(value)) => match i32::try_from(value) {
                Ok(value) => value,
                Err(_) => return selected_socket_raise(call, ExceptionSpec::Badarg),
            },
            Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        selected_ioctl_fd(
            &slot,
            |fd| socket_ioctl::selected_ioctl_by_index(fd, code, index),
            |fd| socket_ioctl::selected_ioctl_by_index_ordinal(fd, code, index),
        )
    } else {
        let interface = match args.with_term_ref(2, selected_ioctl_interface_name) {
            Ok(Ok(value)) => value,
            Ok(Err(exception)) => return selected_socket_raise(call, exception),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        selected_ioctl_fd(
            &slot,
            |fd| socket_ioctl::selected_ioctl_by_name(fd, name, code, &interface),
            |fd| socket_ioctl::selected_ioctl_by_name_ordinal(fd, name, code, &interface),
        )
    };
    selected_ioctl_read_terminal(call, args, result)
}

/// OTP's public `prim_socket:ioctl/4` supplies a numeric request and, for
/// `sifflags`, an already encoded numeric-key flag map to this private NIF.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 4, cost = 10)]
pub fn bif_ps_nif_ioctl_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Set]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => {
            return selected_ioctl_write_terminal(
                call,
                args,
                SelectedIoctlWriteResult::Error("closed"),
            );
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_write_terminal(
                call,
                args,
                SelectedIoctlWriteResult::Error("enotsup"),
            );
        }
    };
    let interface = match args.with_term_ref(2, selected_ioctl_interface_name) {
        Ok(Ok(interface)) => interface,
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };

    if name == "sifflags" {
        match selected_ioctl_encoded_flag_error(args) {
            Ok(true) => {
                return call.return_argument(args, 3).unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            }
            Ok(false) => {}
            Err(exception) => return selected_socket_raise(call, exception),
        }
        // Pinned OTP reads current flags before it inspects the flag map.
        // The slot lock spans both syscalls and the lexical owner borrow.
        let result = selected_ioctl_fd(
            &slot,
            |fd| {
                socket_ioctl::selected_ioctl_set_flags(fd, code, &interface, || {
                    selected_ioctl_flag_changes(args)
                })
            },
            |fd| {
                socket_ioctl::selected_ioctl_set_flags_ordinal(fd, code, &interface, || {
                    selected_ioctl_flag_changes(args)
                })
            },
        );
        return match result {
            Ok(Ok(())) => selected_ioctl_write_terminal(call, args, SelectedIoctlWriteResult::Ok),
            Ok(Err(exception)) => selected_socket_raise(call, exception),
            Err(reason) => {
                selected_ioctl_write_terminal(call, args, SelectedIoctlWriteResult::Error(reason))
            }
        };
    }

    let value = match name {
        "sifmtu" | "siftxqlen" => {
            let integer = match args.with_term_ref(3, |value| value.as_small()) {
                Ok(Some(integer)) => i32::try_from(integer).ok(),
                Ok(None) => None,
                Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
            let Some(integer) = integer else {
                return selected_ioctl_write_terminal(
                    call,
                    args,
                    SelectedIoctlWriteResult::Invalid(if name == "sifmtu" {
                        "mtu"
                    } else {
                        "txqlen"
                    }),
                );
            };
            socket_ioctl::SelectedIoctlWrite::Integer(integer)
        }
        _ => {
            let map = match selected_ioctl_map(args) {
                Ok(map) => map,
                Err(exception) => return selected_socket_raise(call, exception),
            };
            let Some(address) = (match map {
                RegionSetBoundedMapProjection::Pairs(pairs) => selected_ioctl_sockaddr(&pairs),
                RegionSetBoundedMapProjection::NotMap
                | RegionSetBoundedMapProjection::Limit { .. } => None,
            }) else {
                return selected_ioctl_write_terminal(
                    call,
                    args,
                    SelectedIoctlWriteResult::Invalid("sockaddr"),
                );
            };
            socket_ioctl::SelectedIoctlWrite::Sockaddr(address)
        }
    };
    let result = selected_ioctl_fd(
        &slot,
        |fd| socket_ioctl::selected_ioctl_set(fd, code, &interface, value),
        |fd| socket_ioctl::selected_ioctl_set_ordinal(fd, code, &interface, value),
    );
    selected_ioctl_write_terminal(
        call,
        args,
        match result {
            Ok(()) => SelectedIoctlWriteResult::Ok,
            Err(reason) => SelectedIoctlWriteResult::Error(reason),
        },
    )
}
