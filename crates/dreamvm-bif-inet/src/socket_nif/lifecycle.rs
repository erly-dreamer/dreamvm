//! Open, close, listen, accept, connect, bind, shutdown, sockname and peername.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

use super::*;

// ---------------------------------------------------------------------------
// prim_socket:close/1, finalize_close/1, shutdown/2
// ---------------------------------------------------------------------------

/// `prim_socket:close(SockRef) -> ok | {error, _}`
///
/// Drops the socket (closing the fd) and removes the table entry. Returns `ok`
/// so `socket.erl`'s `close` takes its synchronous `ok -> finalize_close` path
/// (no `socket_stop` callback wait).
///
/// OTP: `prim_socket.erl` `close/1` -> `nif_close/1`.
pub(super) fn retire_socket_slot(registry: &PrimSocketRegistry, key: RefKey) {
    if let Some(slot) = registry.remove(&key) {
        // The selected caller already owns the registry transition under the
        // descriptor lock. Cleanup cannot create a second notification.
        assert!(slot.closing.load(Ordering::Acquire));
        stop_all_select(&slot.pending_accept, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.accept_queue);
        stop_all_select(&slot.pending_connect, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_recv, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.read_queue);
        stop_all_select(&slot.pending_recvfrom, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_recvmsg, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_send, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.write_queue);
        slot.active_sendfile
            .lock()
            .expect("active sendfile poisoned")
            .take();
        close_slot_state(&slot);
    }
}

/// OTP's private shutdown leaf applies a directional half-close to the live
/// descriptor. The public `socket:shutdown/2` and TLS transport wrapper both
/// reach this NIF through the loaded `prim_socket.erl` module.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_shutdown",
    arity = 2,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_shutdown_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    // A bare reference is not an esock resource. A closed socket retains its
    // identity snapshot, so it remains valid even though no live slot exists.
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let how = match selected_socket_atom_arg(args, 1) {
        Ok(Some(atom)) if atom.as_str() == "read" => std::net::Shutdown::Read,
        Ok(Some(atom)) if atom.as_str() == "write" => std::net::Shutdown::Write,
        Ok(Some(atom)) if atom.as_str() == "read_write" => std::net::Shutdown::Both,
        Ok(_) => {
            return match args.with_term_ref(1, |value| call.raise_socket_invalid_how(value)) {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(failure)) => {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }
                Err(BifArgAccessRejection::Projection(
                    RegionSetTermProjectionRejection::Allocation,
                )) => selected_socket_raise(call, ExceptionSpec::SystemLimit),
                Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    let result = {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Closed => None,
            // `shutdown(2)` on an in-progress connection reports the host's
            // actual errno; it does not wait for connect completion.
            SockState::Connecting(stream) => Some(socket2::SockRef::from(stream).shutdown(how)),
            SockState::Nonowning { descriptor, .. } => Some(descriptor.shutdown(how)),
            _ => Some(with_host_socket(&state, |socket| socket.shutdown(how))),
        }
    };
    match result {
        None => selected_open_result(call, args, "error", "closed"),
        Some(Ok(())) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Some(Err(error)) => selected_open_result(call, args, "error", io_reason(&error)),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:sockname/1, peername/1
// ---------------------------------------------------------------------------

pub(super) fn local_addr_of(slot: &Slot) -> Option<SocketEndpoint> {
    let st = slot.state.lock().expect("slot lock");
    match &*st {
        SockState::Listener(listener) => socket2::SockRef::from(listener.as_ref())
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr),
        SockState::Stream(s) => Some(s.local.clone()),
        SockState::Udp(socket) => socket.local_endpoint(),
        SockState::Raw(sock) => sock
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr),
        _ => None,
    }
}

pub(super) fn selected_socket_install_failure(
    failure: NativeCallInstallRejection,
) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

pub(super) fn selected_socket_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected prim_socket capability BIF installs at most one terminal")
}

pub(super) fn selected_open_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: &'static str,
    reason: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let kind = builder.atom(Atom::known(kind))?;
        let reason = builder.atom(Atom::known(reason))?;
        let result = builder.tuple(&[kind, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_socket_integer_range<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    argument: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[argument], |builder| {
        let invalid = builder.atom(Atom::known("invalid"))?;
        let range = builder.atom(Atom::known("integer_range"))?;
        let value = builder.argument(0)?;
        let reason = builder.tuple(&[range, value])?;
        let result = builder.tuple(&[invalid, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_open_use_registry(
    args: BifArgs<'_>,
    default: bool,
) -> Result<bool, ExceptionSpec> {
    selected_open_bool_option(args, 3, "use_registry", default)
}

pub(super) fn selected_open_bool_option(
    args: BifArgs<'_>,
    ordinal: usize,
    name: &'static str,
    default: bool,
) -> Result<bool, ExceptionSpec> {
    let option = args.with_term_ref(ordinal, |value| {
        if !matches!(value.class()?, dreamvm_term::LexicalTermClass::Map { .. }) {
            return Ok(None);
        }
        value
            .atom_map_scalar(&Atom::known(name), usize::MAX)
            .map(Some)
    });
    match option {
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Ok(Some(Some((Some(atom), _))))) => match atom.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Ok(default),
        },
        Ok(Ok(Some(_))) => Ok(default),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// OTP's private open leaf prepares a descriptor, then publishes its ref
/// registry entry only after the destination result has installed. A rejected
/// build drops the unregistered descriptor and cannot leak a live socket.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_open",
    arity = 4,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_open_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let protocol = match args.with_term_ref(2, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
            i32::try_from(value).map_err(|_| ())
        }
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())
            .ok_or(()),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => {
            return selected_socket_integer_range(call, args, 2);
        }
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let protocol = match protocol {
        Ok(value) => value,
        Err(_) => return selected_socket_integer_range(call, args, 2),
    };
    let use_registry = match selected_open_use_registry(
        args,
        registry.default_use_registry.load(Ordering::Acquire),
    ) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let domain = match selected_socket_atom_arg(args, 0) {
        Ok(Some(value)) => match value.as_str() {
            "inet" => SockDomain::Inet,
            "inet6" => SockDomain::Inet6,
            "local" => SockDomain::Local,
            _ => return selected_open_result(call, args, "invalid", "domain"),
        },
        Ok(None) => return selected_open_result(call, args, "invalid", "domain"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let typ = match selected_socket_atom_arg(args, 1) {
        Ok(Some(value)) => match value.as_str() {
            "stream" => SockType::Stream,
            "dgram" => SockType::Dgram,
            "seqpacket" => SockType::SeqPacket,
            "raw" => SockType::Raw,
            _ => return selected_open_result(call, args, "invalid", "type"),
        },
        Ok(None) => return selected_open_result(call, args, "invalid", "type"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let s2_type = match typ {
        SockType::Stream => socket2::Type::STREAM,
        SockType::Dgram => socket2::Type::DGRAM,
        SockType::SeqPacket => socket2::Type::SEQPACKET,
        SockType::Raw => socket2::Type::RAW,
    };
    let s2_protocol = (protocol != 0).then(|| socket2::Protocol::from(protocol));
    #[cfg(test)]
    HOST_SOCKET_OPEN_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    let socket = match socket2::Socket::new(s2_domain(domain), s2_type, s2_protocol) {
        Ok(socket) => socket,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let inbox = native_message_inbox::current_or_fallback();
    let effective_protocol = if protocol == 0 {
        match (domain, typ) {
            (SockDomain::Local, _) | (_, SockType::Raw) => libc::IPPROTO_IP,
            (_, SockType::Stream) => libc::IPPROTO_TCP,
            (_, SockType::Dgram) => libc::IPPROTO_UDP,
            (_, SockType::SeqPacket) => IPPROTO_SCTP,
        }
    } else {
        protocol
    };
    let slot = Arc::new(Slot::new(
        SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
        domain,
        typ,
        effective_protocol,
        owner,
        SockState::Raw(socket),
    ));
    let notification = if use_registry {
        match prepare_socket_registry_notification(call, &inbox, true, &reference) {
            Ok(notification) => Some(notification),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        None
    };
    let returned = reference.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let reference = builder.reference(returned)?;
        let result = builder.tuple(&[ok, reference])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        registry.insert(words, slot);
        if let Some(notification) = notification {
            notification.commit(call);
        }
    }
    outcome
}

/// Adopt a caller descriptor through a fresh owned duplicate. The result must
/// install before the descriptor becomes visible in the VM registry.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_open",
    arity = 2,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_open_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let fd = match selected_socket_option_number(args, 0) {
        Ok(Some(fd)) => fd,
        Ok(None) => return selected_socket_integer_range(call, args, 0),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let duplicate = match selected_open_bool_option(args, 1, "dup", true) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let use_registry = match selected_open_bool_option(
        args,
        1,
        "use_registry",
        registry.default_use_registry.load(Ordering::Acquire),
    ) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let option = |name| match args.with_term_ref(1, |value| {
        value.atom_map_scalar(&Atom::known(name), usize::MAX)
    }) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    };
    let domain_option = match option("domain") {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let type_option = match option("type") {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let protocol_option = match option("protocol") {
        Ok(value) => value
            .and_then(|(_, value)| value)
            .and_then(|value| i32::try_from(value).ok()),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let domain = match socket_descriptor::integer_option(fd, libc::SO_DOMAIN).ok() {
        Some(libc::AF_INET) => Some(SockDomain::Inet),
        Some(libc::AF_INET6) => Some(SockDomain::Inet6),
        Some(libc::AF_UNIX) => Some(SockDomain::Local),
        _ => match domain_option {
            Some((Some(atom), _)) => match atom.as_str() {
                "inet" => Some(SockDomain::Inet),
                "inet6" => Some(SockDomain::Inet6),
                "local" => Some(SockDomain::Local),
                _ => None,
            },
            _ => None,
        },
    };
    let Some(domain) = domain else {
        return selected_open_result(call, args, "invalid", "domain");
    };
    let typ = match socket_descriptor::integer_option(fd, libc::SO_TYPE).ok() {
        Some(libc::SOCK_STREAM) => Some(SockType::Stream),
        Some(libc::SOCK_DGRAM) => Some(SockType::Dgram),
        Some(libc::SOCK_SEQPACKET) => Some(SockType::SeqPacket),
        Some(libc::SOCK_RAW) => Some(SockType::Raw),
        _ => match type_option {
            Some((Some(atom), _)) => match atom.as_str() {
                "stream" => Some(SockType::Stream),
                "dgram" => Some(SockType::Dgram),
                "seqpacket" => Some(SockType::SeqPacket),
                "raw" => Some(SockType::Raw),
                _ => None,
            },
            _ => None,
        },
    };
    let Some(typ) = typ else {
        return selected_open_result(call, args, "invalid", "type");
    };
    let protocol = socket_descriptor::integer_option(fd, libc::SO_PROTOCOL)
        .ok()
        .or(protocol_option)
        .unwrap_or(0);
    let listening = socket_descriptor::integer_option(fd, libc::SO_ACCEPTCONN)
        .ok()
        .is_some_and(|value| value != 0);
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let inbox = native_message_inbox::current_or_fallback();
    let notification = if use_registry {
        match prepare_socket_registry_notification(call, &inbox, true, &reference) {
            Ok(notification) => Some(notification),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        None
    };
    let state = if duplicate {
        let descriptor = match socket_descriptor::duplicate(fd) {
            Ok(descriptor) => descriptor,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        let socket = socket2::Socket::from(descriptor);
        if let Err(error) = socket.set_nonblocking(true) {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        match adopted_socket_state(socket, domain, typ, listening) {
            Ok(state) => state,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        }
    } else {
        let descriptor = socket_descriptor::Nonowning(fd);
        if let Err(error) = descriptor.nonblocking() {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        let connected = descriptor.address(true).is_ok();
        SockState::Nonowning {
            descriptor,
            connected,
            connecting: false,
            listening,
        }
    };
    let mut slot = Slot::new(
        SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
        domain,
        typ,
        protocol,
        owner,
        state,
    );
    slot.origin = if duplicate {
        SocketOrigin::Duplicated(fd)
    } else {
        SocketOrigin::Adopted(fd)
    };
    // OTP open_with_fd restores CONNECTED only. Kernel classification still
    // selects the correct I/O shape, but BOUND/LISTENING are logical history
    // established by this handle's later bind/listen calls.
    let returned = reference.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let reference = builder.reference(returned)?;
        let result = builder.tuple(&[ok, reference])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        registry.insert(words, Arc::new(slot));
        if let Some(notification) = notification {
            notification.commit(call);
        }
    }
    outcome
}

pub(super) fn selected_socket_key(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<RefKey, ExceptionSpec> {
    let key = args.with_term_ref(0, |value| {
        value.with_ordinary_ref(|reference| {
            reference.local_parts(&registry.identity_domain)?;
            let ids = reference.ids();
            (ids.len() >= 3).then(|| [ids[0], ids[1], ids[2]])
        })
    });
    match key {
        Ok(Ok(Some(Some(key)))) => Ok(key),
        Ok(Ok(Some(None) | None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// Close the selected descriptor only after installing its return terminal.
/// Cancellation before that point leaves the live registry and fd intact.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_close",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    };
    let state = slot.state.lock().expect("socket slot poisoned");
    if slot.closing.load(Ordering::Acquire) {
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    let notification = if slot.registry.use_registry.load(Ordering::Acquire) {
        match prepare_socket_registry_notification(
            call,
            &slot.registry.registry_inbox,
            false,
            &slot.registry.socket_ref,
        ) {
            Ok(notification) => Some(notification),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        None
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        // This state lock also gates registry enabling and cleanup's close
        // claim. Keep the semantic option unchanged, including for live
        // closing observations and the later closed identity snapshot.
        slot.closing.store(true, Ordering::Release);
        assert_eq!(
            slot.registry.use_registry.load(Ordering::Acquire),
            notification.is_some()
        );
        drop(state);
        retire_socket_slot(&registry, key);
        if let Some(notification) = notification {
            notification.commit(call);
        }
    }
    outcome
}

/// The synchronous selected close path has already retired the descriptor.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_finalize_close",
    arity = 1,
    cost = 2,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_finalize_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        })
}

pub(super) fn selected_listen_host(slot: &Slot, backlog: i32) -> Result<(), &'static str> {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("slot lock");
    if let SockState::Nonowning {
        descriptor,
        listening,
        ..
    } = &mut *state
    {
        descriptor
            .listen(backlog)
            .map_err(|error| io_reason(&error))?;
        *listening = true;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
    if let SockState::Listener(listener) = &*state {
        socket2::SockRef::from(listener.as_ref())
            .listen(backlog)
            .map_err(|error| io_reason(&error))?;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
    if slot.typ.is_message_oriented() {
        let result = match &mut *state {
            SockState::Closed => return Err("closed"),
            SockState::Udp(socket) => socket2::SockRef::from(socket.as_ref()).listen(backlog),
            SockState::Raw(socket) => {
                if let Err(error) = socket
                    .listen(backlog)
                    .and_then(|()| socket.set_nonblocking(true))
                {
                    return Err(io_reason(&error));
                }
                register_raw_datagram(&mut state, slot.domain)
            }
            _ => return Err("einval"),
        };
        result.map_err(|error| io_reason(&error))?;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
    match &mut *state {
        SockState::Closed => Err("closed"),
        SockState::Raw(socket) => {
            socket
                .listen(backlog)
                .and_then(|()| socket.set_nonblocking(true))
                .map_err(|error| io_reason(&error))?;
            convert_raw_state(&mut state, |socket| {
                let listener = match slot.domain {
                    SockDomain::Inet | SockDomain::Inet6 => {
                        let listener: std::net::TcpListener = socket.into();
                        TcpListener::from_std(listener).map(ModernListener::Tcp)
                    }
                    SockDomain::Local => {
                        let listener: std::os::unix::net::UnixListener = socket.into();
                        UnixListener::from_std(listener).map(ModernListener::Unix)
                    }
                };
                listener.map(|listener| SockState::Listener(Arc::new(listener)))
            })
            .map_err(|error| io_reason(&error))?;
            slot.listening.store(true, Ordering::Release);
            Ok(())
        }
        _ => Err("einval"),
    }
}

/// OTP's private listen leaf accepts the signed C `int` backlog and reports
/// integer-range failures using the original argument value.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_listen",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_listen_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let backlog = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => i32::try_from(value).ok(),
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok()),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => None,
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(backlog) = backlog else {
        return selected_socket_integer_range(call, args, 1);
    };
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry
            .closed
            .lock()
            .expect("closed socket map poisoned")
            .contains_key(&key)
        {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    match selected_listen_host(&slot, backlog) {
        Ok(()) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

pub(super) fn selected_select_handle_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<dreamvm_term::Ref>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.with_ordinary_ref(Clone::clone)) {
        Ok(Ok(handle)) => Ok(handle),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// A hard accept error ends the current request and aborts every queued
/// follower with the same host reason. OTP drains the acceptor queue here;
/// promoting another waiter would leave it parked on a failed listener state.
pub(super) fn selected_abort_accept_queue(slot: &Slot, reason: &'static str) {
    let (current, waiting, stale) = {
        let mut queue = slot.accept_queue.lock().expect("accept queue poisoned");
        let mut pending = slot.pending_accept.lock().expect("pending accept poisoned");
        let current = queue.current.take().and_then(|key| pending.remove(&key));
        let waiting = queue
            .waiting
            .drain(..)
            .filter_map(|key| pending.remove(&key))
            .collect::<Vec<_>>();
        let stale = pending
            .drain()
            .map(|(_, registration)| registration)
            .collect::<Vec<_>>();
        (current, waiting, stale)
    };
    let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno name is a valid atom");
    if let Some(registration) = current {
        cancel_select_registration(&registration);
    }
    for registration in waiting {
        cancel_select_registration(&registration);
        publish_select_notification(
            &registration,
            slot.registry.socket_ref.clone(),
            SelectNotification::Abort(reason.clone()),
        );
    }
    for registration in stale {
        cancel_select_registration(&registration);
    }
}

/// OTP permits one queued accept request per process. The active process may
/// retry with a new handle, but a second queued request raises invalid state.
pub(super) fn selected_accept_owner_already_waiting(slot: &Slot, owner: &Pid) -> bool {
    let queue = slot.accept_queue.lock().expect("accept queue poisoned");
    let pending = slot.pending_accept.lock().expect("pending accept poisoned");
    queue.current.is_some_and(|current| {
        pending
            .get(&current)
            .is_some_and(|registration| &registration.owner != owner)
            && queue.waiting.iter().any(|key| {
                pending
                    .get(key)
                    .is_some_and(|registration| &registration.owner == owner)
            })
    })
}

/// OTP's private accept leaf attempts one nonblocking accept. A pending
/// listener retains the request in its FIFO and sends a typed select message
/// when readable; the retry is the only operation that consumes the connection.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_accept",
    arity = 2,
    cost = 50,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_accept_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let listener = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Listener(listener) => SelectedListener::Owned(Arc::clone(listener)),
            SockState::Nonowning {
                descriptor,
                listening: true,
                ..
            } => SelectedListener::Nonowning(*descriptor, slot.domain),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            _ if slot.typ.is_message_oriented() => {
                return selected_open_result(call, args, "error", "enotsup");
            }
            _ => return selected_open_result(call, args, "error", "einval"),
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let handle = match selected_select_handle_arg(args, 1) {
        Ok(handle) => handle,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let owner = async_bif::owning_pid_attribution();
    if owner.is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    if handle.is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let admission = if let (Some(owner), Some(handle)) = (owner.clone(), handle) {
        let words = handle.ids();
        if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
            return selected_open_result(call, args, "error", "system_limit");
        }
        if selected_accept_owner_already_waiting(&slot, &owner) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
        let handle_key = [words[0], words[1], words[2]];
        match admit_operation_ref(
            &slot.accept_queue,
            &slot.pending_accept,
            handle_key,
            handle,
            owner.clone(),
        ) {
            QueueAdmission::Waiting(registration) => {
                let outcome = match call.return_atom(args, Atom::known("select")) {
                    Ok(outcome) => outcome,
                    Err(failure) => {
                        if let Some(registration) = take_owned_queued_select(
                            &slot.accept_queue,
                            &slot.pending_accept,
                            &handle_key,
                            Some(&owner),
                        ) {
                            cancel_select_registration(&registration);
                        }
                        return selected_socket_raise(
                            call,
                            selected_socket_install_failure(failure),
                        );
                    }
                };
                slot.read_selected.store(true, Ordering::Release);
                arm_queued_accept_ready_ref(
                    slot.registry.socket_ref.clone(),
                    registration,
                    listener,
                );
                return outcome;
            }
            QueueAdmission::SystemLimit => {
                return selected_open_result(call, args, "error", "system_limit");
            }
            QueueAdmission::Active(registration) => Some((handle_key, registration)),
        }
    } else {
        None
    };

    let accept_state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*accept_state, SockState::Closed) || slot.closing.load(Ordering::Acquire) {
        drop(accept_state);
        complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
        return selected_open_result(call, args, "error", "closed");
    }
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let use_registry = slot.registry.use_registry.load(Ordering::Acquire);
    let inbox = Arc::clone(&slot.registry.registry_inbox);
    let notification = if use_registry {
        match prepare_socket_registry_notification(call, &inbox, true, &reference) {
            Ok(notification) => Some(notification),
            Err(exception) => {
                drop(accept_state);
                complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
                return selected_socket_raise(call, exception);
            }
        }
    } else {
        None
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .acc_tries += 1;
    let attempt = match &listener {
        SelectedListener::Owned(listener) => try_accept_now(listener),
        SelectedListener::Nonowning(descriptor, domain) => {
            let attempt = descriptor.accept().and_then(|descriptor| {
                let socket = socket2::Socket::from(descriptor);
                match domain {
                    SockDomain::Inet | SockDomain::Inet6 => {
                        TcpStream::from_std(socket.into()).map(ModernStream::Tcp)
                    }
                    SockDomain::Local => {
                        UnixStream::from_std(socket.into()).map(ModernStream::Unix)
                    }
                }
            });
            match attempt {
                Ok(stream) => AcceptNow::Ready(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => AcceptNow::WouldBlock,
                Err(error) => AcceptNow::Error(error),
            }
        }
    };
    drop(accept_state);
    match attempt {
        AcceptNow::Ready(stream) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_success += 1;
            let accepted_owner = owner
                .as_ref()
                .filter(|pid| pid.local_parts(&registry.identity_domain).is_some())
                .cloned();
            let identity = SockIdentity::of(&slot);
            // `essio_accept_accepted` copies these OTP-level receive/control
            // settings from the listener. Meta and select-read remain at the
            // new descriptor's defaults in the pinned implementation.
            let inherited = {
                let otp = slot.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                )
            };
            let accepted = Arc::new(Slot::new(
                SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
                identity.domain,
                identity.typ,
                identity.protocol,
                accepted_owner,
                make_stream_state(stream),
            ));
            {
                let mut otp = accepted.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                ) = inherited;
            }
            let returned = reference.clone();
            let outcome = call.return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let reference = builder.reference(returned)?;
                let result = builder.tuple(&[ok, reference])?;
                builder.select(result)
            });
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(failure) => {
                    complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                registry.insert(words, accepted);
                if let Some(notification) = notification {
                    notification.commit(call);
                }
            }
            complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
            outcome
        }
        AcceptNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_fails += 1;
            selected_abort_accept_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
        AcceptNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_waits += 1;
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some((handle_key, _)) = &admission
                        && let Some(registration) = take_owned_queued_select(
                            &slot.accept_queue,
                            &slot.pending_accept,
                            handle_key,
                            owner.as_ref(),
                        )
                    {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            if let Some((_, registration)) = admission {
                slot.read_selected.store(true, Ordering::Release);
                arm_queued_accept_ready_ref(
                    slot.registry.socket_ref.clone(),
                    registration,
                    listener,
                );
            }
            outcome
        }
    }
}

/// The loaded `prim_socket:connect/3` wrapper encodes one sockaddr or a
/// proper list of sockaddrs before it calls the private NIF. OTP routes the
/// latter through `sctp_connectx`; this host has no linked libsctp helper, as
/// reported by its `nif_info/0` result.
pub(super) enum SelectedConnectAddress {
    Single(SocketEndpoint),
    List,
    Invalid,
}

pub(super) fn selected_connect_address_arg(
    args: BifArgs<'_>,
) -> Result<SelectedConnectAddress, ExceptionSpec> {
    let selected = args.with_term_ref(2, |value| {
        let class = value.class().map_err(|rejection| match rejection {
            RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
            _ => ExceptionSpec::RustPanic,
        })?;
        if !matches!(
            class,
            dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell
        ) {
            return Ok(match selected_endpoint_ref(value)? {
                Some(endpoint) => SelectedConnectAddress::Single(endpoint),
                None => SelectedConnectAddress::Invalid,
            });
        }
        let mut failure = None;
        let visited = value
            .visit_list(usize::MAX, |item| {
                let TermRefListItem::Element(item) = item else {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                };
                match selected_endpoint_ref(item) {
                    Ok(Some(_)) => true,
                    Ok(None) => {
                        failure = Some(ExceptionSpec::Badarg);
                        false
                    }
                    Err(error) => {
                        failure = Some(error);
                        false
                    }
                }
            })
            .map_err(|rejection| match rejection {
                RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            })?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visited {
            RegionSetListVisit::Proper { .. } => Ok(SelectedConnectAddress::List),
            RegionSetListVisit::Improper { .. } | RegionSetListVisit::Cycle { .. } => {
                Ok(SelectedConnectAddress::Invalid)
            }
            RegionSetListVisit::Limit { .. } | RegionSetListVisit::Stopped { .. } => {
                Err(ExceptionSpec::RustPanic)
            }
        }
    });
    match selected {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_connect_finalize<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    owner: &Pid,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let owns_connector = slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .values()
        .any(|registration| &registration.owner == owner);
    if !owns_connector {
        return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
    }
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("socket slot poisoned");
    if let SockState::Nonowning {
        descriptor,
        connected,
        connecting,
        ..
    } = &mut *state
    {
        if !*connecting {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
        let status =
            socket_descriptor::integer_option(descriptor.0, libc::SO_ERROR).and_then(|error| {
                if error == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(error))
                }
            });
        let outcome = match &status {
            Ok(()) => call
                .return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }),
            Err(error) => selected_open_result(call, args, "error", io_reason(error)),
        };
        if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
            *connecting = false;
            *connected = status.is_ok();
            drop(state);
            retire_owner_select(&slot.pending_connect, Some(owner));
        }
        return outcome;
    }
    let SockState::Connecting(stream) = &*state else {
        return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
    };
    // OTP verifies the nonblocking connect with SO_ERROR after the select.
    let status = stream.take_error();
    let outcome = match &status {
        Ok(None) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Ok(Some(error)) | Err(error) => selected_open_result(call, args, "error", io_reason(error)),
    };
    if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        return outcome;
    }
    let SockState::Connecting(stream) = std::mem::replace(&mut *state, SockState::Closed) else {
        unreachable!("selected connect finalize held the slot lock")
    };
    *state = if matches!(status, Ok(None)) {
        make_stream_state(stream)
    } else {
        stream
            .into_socket()
            .map(SockState::Raw)
            .unwrap_or(SockState::Closed)
    };
    drop(state);
    retire_owner_select(&slot.pending_connect, Some(owner));
    outcome
}

/// Private OTP connect leaf. The descriptor and select handle stay owned by
/// the socket registry; only a detached endpoint and canonical reference
/// identity cross the lexical boundary.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_connect",
    arity = 3,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 1) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let address = match selected_connect_address_arg(args) {
        Ok(address) => address,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let endpoint = match address {
        SelectedConnectAddress::Single(endpoint) => endpoint,
        SelectedConnectAddress::List => {
            // This pinned OTP build has no linked `sctp_connectx` helper. Its
            // private NIF raises `notsup` after valid list decoding.
            return selected_socket_raise(call, ExceptionSpec::ErrorName("notsup"));
        }
        SelectedConnectAddress::Invalid => {
            return selected_open_result(call, args, "invalid", "sockaddr");
        }
    };
    let family_matches = matches!(
        (&endpoint, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    );
    if !family_matches {
        return selected_open_result(call, args, "error", "eafnosupport");
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let words = handle.ids();
    if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle_key = [words[0], words[1], words[2]];
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }

    let mut state = slot.state.lock().expect("socket slot poisoned");
    if matches!(
        &*state,
        SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true,
                ..
            }
    ) {
        drop(state);
        let owns_connector = slot
            .pending_connect
            .lock()
            .expect("pending connect poisoned")
            .values()
            .any(|registration| registration.owner == owner);
        return if owns_connector {
            selected_connect_finalize(call, args, &slot, &owner)
        } else {
            selected_open_result(call, args, "error", "already")
        };
    }
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    if let SockState::Nonowning {
        descriptor,
        connected,
        connecting,
        ..
    } = &mut *state
    {
        let descriptor = *descriptor;
        if slot
            .pending_connect
            .lock()
            .expect("pending connect poisoned")
            .try_reserve(1)
            .is_err()
        {
            return selected_open_result(call, args, "error", "system_limit");
        }
        let address = match ordinal_endpoint(&endpoint) {
            Ok(address) => address,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        let in_progress = match descriptor.connect(&address) {
            Ok(()) => false,
            Err(error) if connect_in_progress(&error) && !slot.typ.is_message_oriented() => true,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        if !in_progress {
            *connected = true;
            return call
                .return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    drop(state);
                    close_slot_state(&slot);
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
        }
        *connecting = true;
        let registration = new_select_registration_ref(handle, owner.clone(), true);
        if let Some(previous) = slot
            .pending_connect
            .lock()
            .expect("pending connect poisoned")
            .insert(handle_key, Arc::clone(&registration))
        {
            cancel_select_registration(&previous);
        }
        drop(state);
        let outcome = match call.return_atom(args, Atom::known("select")) {
            Ok(outcome) => outcome,
            Err(failure) => {
                if let Some(registration) =
                    take_owned_select(&slot.pending_connect, &handle_key, Some(&owner))
                {
                    cancel_select_registration(&registration);
                }
                reset_cancelled_connect(&slot);
                return selected_socket_raise(call, selected_socket_install_failure(failure));
            }
        };
        arm_ordinal_ready(
            slot.registry.socket_ref.clone(),
            registration,
            descriptor,
            true,
            Some(Arc::clone(&slot)),
        );
        return outcome;
    }
    if slot.typ.is_message_oriented() {
        let host_result = match &mut *state {
            SockState::Raw(socket) => connect_endpoint(socket, &endpoint),
            SockState::Udp(socket) => {
                connect_endpoint(&socket2::SockRef::from(socket.as_ref()), &endpoint)
            }
            _ => return selected_open_result(call, args, "error", "einval"),
        };
        if let Err(error) = host_result {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        if matches!(&*state, SockState::Raw(_)) {
            let SockState::Raw(socket) = &*state else {
                unreachable!("selected connect inspected a raw datagram descriptor")
            };
            if let Err(error) = socket.set_nonblocking(true) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            if let Err(error) = register_raw_datagram(&mut state, slot.domain) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
        }
        drop(state);
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                close_slot_state(&slot);
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    let SockState::Raw(raw) = &mut *state else {
        return selected_open_result(call, args, "error", "einval");
    };
    if slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .try_reserve(1)
        .is_err()
    {
        return selected_open_result(call, args, "error", "system_limit");
    }
    if let Err(error) = raw.set_nonblocking(true) {
        return selected_open_result(call, args, "error", io_reason(&error));
    }
    let in_progress = match connect_endpoint(raw, &endpoint) {
        Ok(()) => false,
        Err(error) if connect_in_progress(&error) => true,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    let SockState::Raw(raw) = std::mem::replace(&mut *state, SockState::Closed) else {
        unreachable!("selected connect inspected a raw stream descriptor")
    };
    let raw = match probe_reactor_registration(raw) {
        Ok(raw) => raw,
        Err((raw, error)) => {
            *state = SockState::Raw(raw);
            return selected_open_result(call, args, "error", io_reason(&error));
        }
    };
    let stream = match slot.domain {
        SockDomain::Inet | SockDomain::Inet6 => {
            let stream: std::net::TcpStream = raw.into();
            TcpStream::from_std(stream).map(ModernStream::Tcp)
        }
        SockDomain::Local => {
            let stream: std::os::unix::net::UnixStream = raw.into();
            UnixStream::from_std(stream).map(ModernStream::Unix)
        }
    };
    let stream = match stream {
        Ok(stream) => stream,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    if !in_progress {
        *state = make_stream_state(stream);
        drop(state);
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                close_slot_state(&slot);
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    let readiness_socket = socket2::SockRef::from(&stream).try_clone();
    *state = SockState::Connecting(stream);
    let registration = new_select_registration_ref(handle, owner.clone(), true);
    if let Some(previous) = slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .insert(handle_key, Arc::clone(&registration))
    {
        cancel_select_registration(&previous);
    }
    drop(state);
    let outcome = match call.return_atom(args, Atom::known("select")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            if let Some(registration) =
                take_owned_select(&slot.pending_connect, &handle_key, Some(&owner))
            {
                cancel_select_registration(&registration);
            }
            reset_cancelled_connect(&slot);
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        arm_selected_connect_ready(slot, registration, readiness_socket);
    }
    outcome
}

/// The loaded `socket:connect/3` wrapper calls this leaf after consuming a
/// select notification. An early same-owner retry of `/3` takes the same path.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_connect",
    arity = 1,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_connect_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    selected_connect_finalize(call, args, &slot, &owner)
}

/// Register `socket` with the reactor without consuming it on failure.
///
/// Tokio's `from_std` conversions drop their input when registration fails,
/// which closes the descriptor number the slot caches. A dup would carry a new
/// number, so probe with `AsyncFd`, which hands the socket back, and convert
/// only a descriptor the reactor has just accepted.
pub(super) fn probe_reactor_registration(
    socket: socket2::Socket,
) -> Result<socket2::Socket, (socket2::Socket, io::Error)> {
    match tokio::io::unix::AsyncFd::try_new(socket) {
        Ok(registered) => Ok(registered.into_inner()),
        Err(error) => {
            let (socket, error) = error.into_parts();
            Err((socket, error))
        }
    }
}

/// Convert the raw descriptor in `state` into its reactor-backed state.
///
/// A failed registration leaves the slot raw on the same descriptor number,
/// so the caller may retry and the slot's cached number stays valid.
pub(super) fn convert_raw_state(
    state: &mut SockState,
    convert: impl FnOnce(socket2::Socket) -> io::Result<SockState>,
) -> io::Result<()> {
    let SockState::Raw(raw) = std::mem::replace(state, SockState::Closed) else {
        unreachable!("conversion inspected a raw descriptor")
    };
    let raw = match probe_reactor_registration(raw) {
        Ok(raw) => raw,
        Err((raw, error)) => {
            *state = SockState::Raw(raw);
            return Err(error);
        }
    };
    *state = convert(raw)?;
    Ok(())
}

pub(super) fn register_raw_datagram(state: &mut SockState, domain: SockDomain) -> io::Result<()> {
    convert_raw_state(state, |socket| {
        ModernDatagram::from_socket(domain, socket).map(|socket| SockState::Udp(Arc::new(socket)))
    })
}

pub(super) fn selected_bind_host(
    slot: &Slot,
    endpoint: &SocketEndpoint,
) -> Result<(), &'static str> {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let family_matches = matches!(
        (endpoint, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    );
    if !family_matches {
        return Err("eafnosupport");
    }
    let mut state = slot.state.lock().expect("slot lock");
    if let SockState::Nonowning { descriptor, .. } = &*state {
        let address = ordinal_endpoint(endpoint).map_err(|error| io_reason(&error))?;
        descriptor
            .bind(&address)
            .map_err(|error| io_reason(&error))?;
        slot.bound.store(true, Ordering::Release);
        return Ok(());
    }
    match &mut *state {
        SockState::Raw(socket) => {
            bind_endpoint(socket, endpoint).map_err(|error| io_reason(&error))?;
            if slot.typ.is_message_oriented() {
                socket
                    .set_nonblocking(true)
                    .map_err(|error| io_reason(&error))?;
                register_raw_datagram(&mut state, slot.domain)
                    .map_err(|error| io_reason(&error))?;
            }
            slot.bound.store(true, Ordering::Release);
            Ok(())
        }
        SockState::Udp(socket) if !slot.bound.load(Ordering::Acquire) => {
            bind_endpoint(&socket2::SockRef::from(socket.as_ref()), endpoint)
                .map_err(|error| io_reason(&error))?;
            slot.bound.store(true, Ordering::Release);
            Ok(())
        }
        SockState::Closed => Err("closed"),
        _ => Err("einval"),
    }
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_bind",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_bind_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let endpoint = match selected_endpoint_arg(args, 1) {
        Ok(Some(endpoint)) => endpoint,
        Ok(None) => return selected_open_result(call, args, "invalid", "sockaddr"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    match selected_bind_host(&slot, &endpoint) {
        Ok(()) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

pub(super) fn selected_endpoint_query<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    peer: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let endpoint = if peer {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Stream(stream) => Ok(stream.peer.clone()),
            SockState::Udp(socket) => socket2::SockRef::from(socket.as_ref())
                .peer_addr()
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval")),
            SockState::Closed => Err("closed"),
            SockState::Nonowning { descriptor, .. } => descriptor
                .address(true)
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval")),
            _ => Err("enotconn"),
        }
    } else {
        let state = slot.state.lock().expect("slot lock");
        if let SockState::Nonowning { descriptor, .. } = &*state {
            descriptor
                .address(false)
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval"))
        } else {
            drop(state);
            local_addr_of(&slot).ok_or("einval")
        }
    };
    let endpoint = match endpoint {
        Ok(endpoint) => endpoint,
        Err(reason) => return selected_open_result(call, args, "error", reason),
    };
    call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let endpoint = selected_endpoint_map(builder, endpoint)?;
        let result = builder.tuple(&[ok, endpoint])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sockname",
    arity = 1,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sockname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_endpoint_query(call, args, false)
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_peername",
    arity = 1,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_peername_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_endpoint_query(call, args, true)
}

/// Helper for modern `bind/3` and `nif_bind/3`.
pub(super) fn selected_bind_3<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = registry.get(&key);
    let closed_info = registry.closed_info(&key);
    if slot.is_none() && closed_info.is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let domain = slot
        .as_ref()
        .map(|s| s.domain)
        .or_else(|| closed_info.as_ref().map(|c| c.domain))
        .expect("slot or closed_info is Some");

    let is_list = match args.with_term_ref(1, |value| {
        Ok(matches!(
            value.class()?,
            dreamvm_term::LexicalTermClass::ListCell | dreamvm_term::LexicalTermClass::Nil
        ))
    }) {
        Ok(Ok(is_list)) => is_list,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    if !is_list {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }

    if domain == SockDomain::Local {
        return selected_open_result(call, args, "invalid", "sockaddr");
    }

    let mut addrs: Vec<SocketAddr> = Vec::new();
    let mut decode_error = false;
    let visit_result = args.with_term_ref(1, |value| {
        if value.is_nil() {
            return Ok(false);
        }
        let visited = value.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(item) = item else {
                decode_error = true;
                return false;
            };
            match selected_endpoint_ref(item) {
                Ok(Some(SocketEndpoint::Inet(addr))) => match (domain, addr) {
                    (SockDomain::Inet, SocketAddr::V4(_)) => {
                        addrs.push(addr);
                        true
                    }
                    (SockDomain::Inet6, SocketAddr::V4(_) | SocketAddr::V6(_)) => {
                        addrs.push(addr);
                        true
                    }
                    _ => {
                        decode_error = true;
                        false
                    }
                },
                _ => {
                    decode_error = true;
                    false
                }
            }
        });
        match visited {
            Ok(RegionSetListVisit::Proper { elements }) if elements > 0 && !decode_error => {
                Ok(true)
            }
            _ => Ok(false),
        }
    });

    match visit_result {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return selected_open_result(call, args, "invalid", "sockaddr"),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    }

    let action = match selected_socket_atom_arg(args, 2) {
        Ok(Some(atom)) if atom.as_str() == "add" => Some(100),
        Ok(Some(atom)) if atom.as_str() == "remove" => Some(101),
        Ok(_) => return selected_open_result(call, args, "invalid", "action"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(optname) = action else {
        return selected_open_result(call, args, "invalid", "action");
    };

    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    let mut state = slot.state.lock().expect("slot lock");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }

    for addr in addrs {
        let res = match addr {
            SocketAddr::V4(v4) => {
                let mut bytes = [0u8; 16];
                bytes[0..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
                bytes[2..4].copy_from_slice(&v4.port().to_be_bytes());
                bytes[4..8].copy_from_slice(&v4.ip().octets());
                crate::raw_sockopt::raw_setsockopt_ordinal(
                    slot.primary_fd,
                    libc::IPPROTO_SCTP,
                    optname,
                    &bytes,
                )
            }
            SocketAddr::V6(v6) => {
                let mut bytes = [0u8; 28];
                bytes[0..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
                bytes[2..4].copy_from_slice(&v6.port().to_be_bytes());
                bytes[4..8].copy_from_slice(&v6.flowinfo().to_ne_bytes());
                bytes[8..24].copy_from_slice(&v6.ip().octets());
                bytes[24..28].copy_from_slice(&v6.scope_id().to_ne_bytes());
                crate::raw_sockopt::raw_setsockopt_ordinal(
                    slot.primary_fd,
                    libc::IPPROTO_SCTP,
                    optname,
                    &bytes,
                )
            }
        };
        if let Err(error) = res {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
    }

    if let SockState::Raw(socket) = &mut *state
        && slot.typ.is_message_oriented()
    {
        if let Err(error) = socket.set_nonblocking(true) {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        if let Err(error) = register_raw_datagram(&mut state, slot.domain) {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
    }
    slot.bound.store(true, Ordering::Release);
    drop(state);

    call.return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        })
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_bind",
    arity = 3,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_bind_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_bind_3(call, args)
}

/// Helper for modern `peeloff/2` and `nif_peeloff/2`.
pub(super) fn selected_peeloff<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = registry.get(&key);
    let closed_info = registry.closed_info(&key);
    if slot.is_none() && closed_info.is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let protocol = slot
        .as_ref()
        .map(|s| s.protocol)
        .or_else(|| closed_info.as_ref().map(|c| c.protocol))
        .expect("slot or closed_info is Some");
    if protocol != IPPROTO_SCTP {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let assoc_id = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
            u32::try_from(value).map_err(|_| ())
        }
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())
            .map(|v| v as u32)
            .ok_or(()),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => return selected_socket_integer_range(call, args, 1),
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let assoc_id = match assoc_id {
        Ok(id) => id as i32,
        Err(()) => return selected_socket_integer_range(call, args, 1),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    let state = slot.state.lock().expect("slot lock");
    if matches!(&*state, SockState::Closed) || slot.closing.load(Ordering::Acquire) {
        return selected_open_result(call, args, "error", "closed");
    }
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let use_registry = slot.registry.use_registry.load(Ordering::Acquire);
    let inbox = Arc::clone(&slot.registry.registry_inbox);
    let notification = if use_registry {
        match prepare_socket_registry_notification(call, &inbox, true, &reference) {
            Ok(notification) => Some(notification),
            Err(exception) => return selected_socket_raise(call, exception),
        }
    } else {
        None
    };

    let mut buf = [0u8; 8];
    buf[0..4].copy_from_slice(&assoc_id.to_ne_bytes());
    buf[4..8].copy_from_slice(&0_i32.to_ne_bytes());
    let attempt = crate::raw_sockopt::raw_getsockopt_into_ordinal(
        slot.primary_fd,
        libc::IPPROTO_SCTP,
        102,
        &mut buf,
    );
    drop(state);
    match attempt {
        Err(error) => selected_open_result(call, args, "error", io_reason(&error)),
        Ok(_) => {
            let new_fd = i32::from_ne_bytes(buf[4..8].try_into().unwrap());
            let raw = crate::raw_sockopt::adopt_raw_socket(new_fd);
            if let Err(error) = raw.set_nonblocking(true) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let raw = match probe_reactor_registration(raw) {
                Ok(raw) => raw,
                Err((_, error)) => {
                    return selected_open_result(call, args, "error", io_reason(&error));
                }
            };
            let stream = match tokio::net::TcpStream::from_std(raw.into()) {
                Ok(stream) => stream,
                Err(error) => {
                    return selected_open_result(call, args, "error", io_reason(&error));
                }
            };
            let stream = ModernStream::Tcp(stream);
            let owner = async_bif::owning_pid_attribution()
                .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
            let inherited = {
                let otp = slot.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                )
            };
            let peeled = Arc::new(Slot::new(
                SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
                slot.domain,
                SockType::Stream,
                IPPROTO_SCTP,
                owner,
                make_stream_state(stream),
            ));
            {
                let mut otp = peeled.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                ) = inherited;
            }
            let returned = reference.clone();
            let outcome = call.return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let reference = builder.reference(returned)?;
                let result = builder.tuple(&[ok, reference])?;
                builder.select(result)
            });
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                registry.insert(words, peeled);
                if let Some(notification) = notification {
                    notification.commit(call);
                }
            }
            outcome
        }
    }
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_peeloff",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_peeloff_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_peeloff(call, args)
}

/// Helper for modern `socknames/2`, `nif_socknames/2`, `peernames/2`, `nif_peernames/2`.
pub(super) fn selected_multihoming_query<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    peer: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = registry.get(&key);
    let closed_info = registry.closed_info(&key);
    if slot.is_none() && closed_info.is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let assoc_id = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
            u32::try_from(value).map_err(|_| ())
        }
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())
            .map(|v| v as u32)
            .ok_or(()),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => return selected_socket_integer_range(call, args, 1),
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let assoc_id = match assoc_id {
        Ok(id) => id as i32,
        Err(()) => return selected_socket_integer_range(call, args, 1),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "ebadf");
    };
    let state = slot.state.lock().expect("slot lock");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "ebadf");
    }
    drop(state);

    let optname = if peer { 108 } else { 109 };
    let mut buf_size = 4096;
    let mut buf = vec![0u8; buf_size];
    let len = loop {
        buf[0..4].copy_from_slice(&assoc_id.to_ne_bytes());
        buf[4..8].copy_from_slice(&0u32.to_ne_bytes());
        match crate::raw_sockopt::raw_getsockopt_into_ordinal(
            slot.primary_fd,
            libc::IPPROTO_SCTP,
            optname,
            &mut buf,
        ) {
            Ok(len) => break Ok(len),
            Err(error) if error.raw_os_error() == Some(libc::ENOMEM) && buf_size < 0x21000 => {
                buf_size += 4096;
                buf.resize(buf_size, 0);
            }
            Err(error) => break Err(error),
        }
    };
    let _len = match len {
        Ok(len) => len,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };

    let addr_num = u32::from_ne_bytes(buf[4..8].try_into().unwrap()) as usize;
    let mut endpoints = Vec::with_capacity(addr_num);
    let mut offset = 8;
    while endpoints.len() < addr_num && offset < buf.len() {
        if offset + 2 > buf.len() {
            break;
        }
        let family = i32::from(u16::from_ne_bytes(
            buf[offset..offset + 2].try_into().unwrap(),
        ));
        if family == libc::AF_INET {
            if offset + 16 > buf.len() {
                break;
            }
            let port = u16::from_be_bytes(buf[offset + 2..offset + 4].try_into().unwrap());
            let ip_bytes: [u8; 4] = buf[offset + 4..offset + 8].try_into().unwrap();
            endpoints.push(SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(ip_bytes),
                port,
            ))));
            offset += 16;
        } else if family == libc::AF_INET6 {
            if offset + 28 > buf.len() {
                break;
            }
            let port = u16::from_be_bytes(buf[offset + 2..offset + 4].try_into().unwrap());
            let flowinfo = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
            let ip_bytes: [u8; 16] = buf[offset + 8..offset + 24].try_into().unwrap();
            let scope_id = u32::from_ne_bytes(buf[offset + 24..offset + 28].try_into().unwrap());
            endpoints.push(SocketEndpoint::Inet(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip_bytes),
                port,
                flowinfo,
                scope_id,
            ))));
            offset += 28;
        } else {
            break;
        }
    }

    call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let mut list = builder.nil()?;
        for ep in endpoints.into_iter().rev() {
            let elem = selected_endpoint_map(builder, ep)?;
            list = builder.cons(elem, list)?;
        }
        let result = builder.tuple(&[ok, list])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_socknames",
    arity = 2,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_socknames_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_multihoming_query(call, args, false)
}

#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_peernames",
    arity = 2,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_peernames_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_multihoming_query(call, args, true)
}
