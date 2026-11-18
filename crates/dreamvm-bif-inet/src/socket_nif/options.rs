//! Option level and value parsing, plain and structured get and set.

use super::*;

pub(super) fn selected_socket_atom_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<Atom>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.as_atom()) {
        Ok(Ok(atom)) => Ok(atom),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_socket_option_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<(Atom, Atom)>, ExceptionSpec> {
    let option = args.with_term_ref(ordinal, |value| {
        if value.tuple_arity()? != Some(2) {
            return Ok(None);
        }
        let Some(level) = value.with_tuple_element(0, |field| field.as_atom())? else {
            return Ok(None);
        };
        let Some(level) = level? else {
            return Ok(None);
        };
        let Some(name) = value.with_tuple_element(1, |field| field.as_atom())? else {
            return Ok(None);
        };
        Ok(name?.map(|name| (level, name)))
    });
    match option {
        Ok(Ok(option)) => Ok(option),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_socket_option_number(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<i32>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => Ok(i32::try_from(value).ok()),
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => Ok(i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => Ok(None),
        Ok(Ok(_)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_option_projection_failure(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

pub(super) fn selected_rcvbuf_size(value: TermRef<'_>) -> Result<Option<usize>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "default")
    {
        return Ok(Some(OTP_RECV_BUFFER_SIZE_DEFAULT));
    }
    match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        RegionSetIntegerSignMagnitude::Nonnegative(size) if size > 0 => {
            Ok(usize::try_from(size).ok())
        }
        _ => Ok(None),
    }
}

pub(super) fn selected_rcvbuf_value(
    value: TermRef<'_>,
) -> Result<Option<(u32, usize)>, ExceptionSpec> {
    if let Some(size) = selected_rcvbuf_size(value)? {
        return Ok(Some((0, size)));
    }
    if value
        .tuple_arity()
        .map_err(selected_option_projection_failure)?
        != Some(2)
    {
        return Ok(None);
    }
    let Some(reads) = value
        .with_tuple_element(0, |part| part.integer_sign_magnitude())
        .map_err(selected_option_projection_failure)?
    else {
        return Ok(None);
    };
    let reads = match reads.map_err(selected_option_projection_failure)? {
        RegionSetIntegerSignMagnitude::Nonnegative(reads) if reads > 0 => {
            match u32::try_from(reads) {
                Ok(reads) => reads,
                Err(_) => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let Some(size) = value
        .with_tuple_element(1, selected_rcvbuf_size)
        .map_err(selected_option_projection_failure)?
    else {
        return Ok(None);
    };
    Ok(size?.map(|size| (reads, size)))
}

pub(super) fn selected_controller_pid_arg(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<Option<Pid>, ExceptionSpec> {
    match args.with_term_ref(3, |value| value.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) => Ok(pid
            .local_parts(&registry.identity_domain)
            .is_some()
            .then_some(pid)),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(rejection)) => Err(selected_option_projection_failure(rejection)),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_not_socket_controller<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let not_owner = builder.atom(Atom::known("not_owner"))?;
        let detail = builder.tuple(&[invalid, not_owner])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Publish option 1003 under the same registry lock used by owner-exit
/// reclamation. Existing reader and writer requestors retain their original
/// PID, as in OTP; transferring descriptor control does not transfer a select.
pub(super) fn selected_set_controller<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    registry: &PrimSocketRegistry,
    key: RefKey,
    slot: &Arc<Slot>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(caller) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if caller.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(process_liveness) = registry.process_liveness.get() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    let mut slots = registry
        .slots
        .lock()
        .expect("prim_socket registry poisoned");
    if !slots
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, slot))
    {
        return selected_open_result(call, args, "error", "closed");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) || slot.closing.load(Ordering::Acquire) {
        return selected_open_result(call, args, "error", "closed");
    }
    let mut owner = slot.owner.lock().expect("socket owner poisoned");
    if owner.as_ref() != Some(&caller) {
        return selected_not_socket_controller(call, args);
    }
    let target = match selected_controller_pid_arg(args, registry) {
        Ok(Some(target)) => target,
        Ok(None) => return selected_open_result(call, args, "invalid", "value"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    // The LiveSet close observer obtains `slots` after marking a PID closing.
    // A dead-before-transfer target closes here; a death after this read
    // waits for this lock and closes the newly published controller instead.
    let target_alive = process_liveness(&target);
    let notification = if !target_alive && slot.registry.use_registry.load(Ordering::Acquire) {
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
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if target_alive {
            *owner = Some(target);
        } else {
            // The existing closing flag owns the one-shot notification.
            // Preserve the semantic registry option for closing observations
            // and the closed snapshot, as OTP does after descriptor close.
            slot.closing.store(true, Ordering::Release);
            assert_eq!(
                slot.registry.use_registry.load(Ordering::Acquire),
                notification.is_some()
            );
        }
    }
    drop(owner);
    drop(state);
    let dead_slot = if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if target_alive {
            None
        } else {
            registry.retain_closed_slot(key, slot);
            Some(
                slots
                    .remove(&key)
                    .expect("validated socket must remain under the registry lock"),
            )
        }
    } else {
        None
    };
    drop(slots);
    if let Some(dead_slot) = dead_slot {
        close_slot_after_controller_exit(&dead_slot);
        if let Some(notification) = notification {
            notification.commit(call);
        }
    }
    outcome
}

pub(super) enum SelectedOptionLevel {
    Otp,
    Native(i32),
    IntegerRange,
}

pub(super) fn selected_option_level(
    args: BifArgs<'_>,
) -> Result<SelectedOptionLevel, ExceptionSpec> {
    match selected_socket_atom_arg(args, 1)? {
        Some(atom) if atom.as_str() == "otp" => Ok(SelectedOptionLevel::Otp),
        Some(atom) if atom.as_str() == "socket" => {
            Ok(SelectedOptionLevel::Native(libc::SOL_SOCKET))
        }
        Some(atom) if atom.as_str() == "sctp" => {
            Ok(SelectedOptionLevel::Native(crate::sctp_sys::IPPROTO_SCTP))
        }
        Some(_) => Err(ExceptionSpec::Badarg),
        None => Ok(match selected_socket_option_number(args, 1)? {
            Some(level) => SelectedOptionLevel::Native(level),
            None => SelectedOptionLevel::IntegerRange,
        }),
    }
}

pub(super) fn selected_plain_option(level: i32, number: i32) -> Option<&'static PlainOpt> {
    OPTION_LEVELS
        .iter()
        .flat_map(|(_, options)| options.iter())
        .find(|option| option.hosted && option.sys_level == level && option.sys_opt == number)
}

pub(super) enum SelectedOptionValue {
    Bool(bool),
    Integer(i64),
    String(Vec<u8>),
    Binary(Vec<u8>),
    Atom(&'static str),
    Linger(bool, i32),
    Tos(i32),
    Ipv4([u8; 4]),
}

pub(super) fn selected_option_string(
    value: TermRef<'_>,
    max: usize,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let dreamvm_term::LexicalTermClass::Binary { bit_len } =
        value.class().map_err(selected_option_projection_failure)?
        && bit_len % 8 == 0
    {
        let length = usize::try_from(bit_len / 8)
            .unwrap_or(usize::MAX)
            .min(max.saturating_sub(1));
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        bytes.resize(length, 0);
        if value
            .with_binary_window(0, length, |window| bytes.copy_from_slice(window))
            .map_err(selected_option_projection_failure)?
            .is_none()
        {
            return Err(ExceptionSpec::RustPanic);
        }
        if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
            bytes.truncate(nul);
        }
        return Ok(Some(bytes));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(max)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut invalid = false;
    let visited = value
        .visit_list(max, |item| {
            let TermRefListItem::Element(element) = item else {
                invalid = true;
                return false;
            };
            let Some(byte) = element
                .as_small()
                .and_then(|value| u8::try_from(value).ok())
            else {
                invalid = true;
                return false;
            };
            bytes.push(byte);
            true
        })
        .map_err(selected_option_projection_failure)?;
    Ok(
        if !invalid && bytes.len() < max && matches!(visited, RegionSetListVisit::Proper { .. }) {
            Some(bytes)
        } else {
            None
        },
    )
}

pub(super) fn selected_option_payload(
    value: TermRef<'_>,
    shape: OptShape,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    let integer = match shape {
        OptShape::Str { max, .. } => return selected_option_string(value, max),
        OptShape::Bool => match value
            .as_atom()
            .map_err(selected_option_projection_failure)?
        {
            Some(atom) if atom.as_str() == "true" => Some(1),
            Some(atom) if atom.as_str() == "false" => Some(0),
            _ => None,
        },
        OptShape::Int | OptShape::Uint => match value
            .integer_sign_magnitude()
            .map_err(selected_option_projection_failure)?
        {
            RegionSetIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
            RegionSetIntegerSignMagnitude::Negative(value) => {
                i64::try_from(value).ok().and_then(i64::checked_neg)
            }
            _ => None,
        },
    };
    let Some(integer) = integer else {
        return Ok(None);
    };
    let encoded = if shape == OptShape::Uint {
        u32::try_from(integer).ok().map(u32::to_ne_bytes)
    } else {
        i32::try_from(integer).ok().map(i32::to_ne_bytes)
    };
    let Some(encoded) = encoded else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(encoded.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    bytes.extend_from_slice(&encoded);
    Ok(Some(bytes))
}

pub(super) fn selected_plain_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(option) = selected_plain_option(level, number) else {
        return selected_structured_get(call, args, slot, level, number);
    };
    if option.access == OptAccess::WriteOnly {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let value = match option.shape {
        OptShape::Str { max, strip_nul } => {
            let size = if strip_nul { max } else { max + 1 };
            let mut bytes = Vec::new();
            if bytes.try_reserve_exact(size).is_err() {
                return selected_socket_raise(call, ExceptionSpec::SystemLimit);
            }
            bytes.resize(size, 0);
            let state = slot.state.lock().expect("socket slot poisoned");
            if matches!(&*state, SockState::Closed) {
                return selected_open_result(call, args, "error", "closed");
            }
            let length = match crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                level,
                number,
                &mut bytes,
            ) {
                Ok(length) => length,
                Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
            };
            drop(state);
            bytes.truncate(length);
            if strip_nul && bytes.last() == Some(&0) {
                bytes.pop();
            }
            SelectedOptionValue::String(bytes)
        }
        _ => {
            // OTP's scalar helpers initialize a full C int to zero and read
            // it even when the kernel reports fewer bytes (IPv6 ancillary
            // toggles can return an empty value). Keep the initialized tail.
            let mut bytes = [0u8; std::mem::size_of::<libc::c_int>()];
            let state = slot.state.lock().expect("socket slot poisoned");
            if matches!(&*state, SockState::Closed) {
                return selected_open_result(call, args, "error", "closed");
            }
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                level,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            drop(state);
            match option.shape {
                OptShape::Bool => SelectedOptionValue::Bool(i32::from_ne_bytes(bytes) != 0),
                OptShape::Uint => {
                    SelectedOptionValue::Integer(i64::from(u32::from_ne_bytes(bytes)))
                }
                _ => SelectedOptionValue::Integer(i64::from(i32::from_ne_bytes(bytes))),
            }
        }
    };
    selected_option_return(call, args, value)
}

pub(super) fn selected_option_return<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: SelectedOptionValue,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let value = match value {
            SelectedOptionValue::Bool(value) => {
                builder.atom(Atom::known(if value { "true" } else { "false" }))?
            }
            SelectedOptionValue::Integer(value) => builder.signed_integer(value)?,
            SelectedOptionValue::Binary(bytes) => builder.binary(bytes)?,
            SelectedOptionValue::Atom(value) => builder.atom(Atom::known(value))?,
            SelectedOptionValue::Ipv4(address) => {
                let a = builder.small(i64::from(address[0]))?;
                let b = builder.small(i64::from(address[1]))?;
                let c = builder.small(i64::from(address[2]))?;
                let d = builder.small(i64::from(address[3]))?;
                builder.tuple(&[a, b, c, d])?
            }
            SelectedOptionValue::Tos(value) => {
                let native = builder.signed_integer(i64::from(value))?;
                let dscp = (value & 0xfc) >> 2;
                let dscp = match ip_tos_name(IP_TOS_DSCP_CODES, dscp) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(dscp))?,
                };
                let precedence = (value & 0xe0) >> 5;
                let precedence = match ip_tos_name(IP_TOS_PRECEDENCE_CODES, precedence) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(precedence))?,
                };
                let tos = (value & 0x1e) >> 1;
                let tos = match ip_tos_name(IP_TOS_LEGACY_CODES, tos) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(tos))?,
                };
                let tos = builder.ordered_atom_map(&[
                    (Atom::known("precedence"), precedence),
                    (Atom::known("tos"), tos),
                ])?;
                builder.ordered_atom_map(&[
                    (Atom::known("dscp"), dscp),
                    (Atom::known("native"), native),
                    (Atom::known("tos"), tos),
                ])?
            }
            SelectedOptionValue::Linger(onoff, seconds) => {
                let onoff = builder.atom(Atom::known(if onoff { "true" } else { "false" }))?;
                let seconds = builder.small(i64::from(seconds))?;
                builder.ordered_atom_map(&[
                    (Atom::known("linger"), seconds),
                    (Atom::known("onoff"), onoff),
                ])?
            }
            SelectedOptionValue::String(bytes) => {
                let mut list = builder.nil()?;
                for byte in bytes.into_iter().rev() {
                    let byte = builder.small(i64::from(byte))?;
                    list = builder.cons(byte, list)?;
                }
                list
            }
        };
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_structured_option(
    level: i32,
    number: i32,
) -> Option<(&'static str, &'static str)> {
    if level == crate::sctp_sys::IPPROTO_SCTP && number == crate::sctp_sys::SCTP_RTOINFO {
        return None;
    }
    STRUCTURED_OPTIONS.iter().find_map(|(name, options)| {
        let native_level = match *name {
            "socket" => libc::SOL_SOCKET,
            "ip" => libc::IPPROTO_IP,
            "ipv6" => libc::IPPROTO_IPV6,
            "sctp" => crate::sctp_sys::IPPROTO_SCTP,
            _ => return None,
        };
        if native_level != level {
            return None;
        }
        options
            .iter()
            .find(|option| selected_nif_option_number(name, option) == Some(number))
            .map(|option| (*name, *option))
    })
}

pub(super) fn selected_option_host<T>(
    slot: &Slot,
    operation: impl FnOnce(i32) -> io::Result<T>,
) -> Result<T, &'static str> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return Err("closed");
    }
    operation(slot.primary_fd).map_err(|error| io_reason(&error))
}

pub(super) fn selected_option_int(fd: i32, level: i32, number: i32) -> io::Result<i32> {
    let mut bytes = [0u8; std::mem::size_of::<libc::c_int>()];
    crate::raw_sockopt::raw_getsockopt_into_ordinal(fd, level, number, &mut bytes)?;
    Ok(i32::from_ne_bytes(bytes))
}

fn sockaddr_to_storage_bytes(sa: &socket2::SockAddr) -> [u8; 128] {
    let mut out = [0u8; 128];
    if let Some(socket_addr) = sa.as_socket() {
        let (bytes, _) = crate::sctp_sys::sockaddr_to_bytes(&socket_addr);
        bytes
    } else {
        out[0..2].copy_from_slice(&(libc::AF_UNSPEC as u16).to_ne_bytes());
        out
    }
}

fn encode_sctp_sockaddr<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    if bytes.len() < 2 {
        let addr = builder.binary(bytes.to_vec())?;
        let family = builder.atom(Atom::known("unspec"))?;
        return builder
            .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)]);
    }
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
    match i32::from(family) {
        libc::AF_INET if bytes.len() >= 8 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let a = builder.small(i64::from(bytes[4]))?;
            let b = builder.small(i64::from(bytes[5]))?;
            let c = builder.small(i64::from(bytes[6]))?;
            let d = builder.small(i64::from(bytes[7]))?;
            let addr = builder.tuple(&[a, b, c, d])?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(port))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        libc::AF_INET6 if bytes.len() >= 28 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let flowinfo = u32::from_ne_bytes(bytes[4..8].try_into().expect("checked sockaddr"));
            let mut addr_parts = Vec::with_capacity(8);
            for i in 0..8 {
                let part = u16::from_be_bytes([bytes[8 + i * 2], bytes[8 + i * 2 + 1]]);
                addr_parts.push(builder.small(i64::from(part))?);
            }
            let addr = builder.tuple(&addr_parts)?;
            let scope_id = u32::from_ne_bytes(bytes[24..28].try_into().expect("checked sockaddr"));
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
        _ => {
            let family_atom = if i32::from(family) == libc::AF_UNSPEC {
                builder.atom(Atom::known("unspec"))?
            } else {
                builder.small(i64::from(family))?
            };
            let addr = builder.binary(bytes[2..].to_vec())?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family_atom),
            ])
        }
    }
}

fn encode_sctp_spinfo_state<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    state: i32,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match state {
        0 => builder.atom(Atom::known("inactive")),
        1 => builder.atom(Atom::known("potentially_failed")),
        2 => builder.atom(Atom::known("active")),
        3 => builder.atom(Atom::known("unconfirmed")),
        0xffff => builder.atom(Atom::known("unknown")),
        other => builder.signed_integer(i64::from(other)),
    }
}

fn encode_sctp_sstat_state<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    state: i32,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match state {
        0 => builder.atom(Atom::known("empty")),
        1 => builder.atom(Atom::known("closed")),
        2 => builder.atom(Atom::known("cookie_wait")),
        3 => builder.atom(Atom::known("cookie_echoed")),
        4 => builder.atom(Atom::known("established")),
        5 => builder.atom(Atom::known("shutdown_pending")),
        6 => builder.atom(Atom::known("shutdown_sent")),
        7 => builder.atom(Atom::known("shutdown_received")),
        8 => builder.atom(Atom::known("shutdown_ack_sent")),
        other => builder.signed_integer(i64::from(other)),
    }
}

fn encode_sctp_assoc_id<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    assoc_id: i32,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    if assoc_id >= 0 {
        builder.small(i64::from(assoc_id))
    } else {
        builder.unsigned_integer(assoc_id as u32 as u64)
    }
}

fn encode_sctp_paddrinfo<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    info: &crate::sctp_sys::SctpPaddrInfo,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let esock_name = builder.atom(Atom::known("sctp_paddrinfo"))?;
    let address = encode_sctp_sockaddr(builder, &info.address)?;
    let assoc_id = encode_sctp_assoc_id(builder, info.assoc_id)?;
    let cwnd = builder.unsigned_integer(u64::from(info.cwnd))?;
    let mtu = builder.unsigned_integer(u64::from(info.mtu))?;
    let rto = builder.unsigned_integer(u64::from(info.rto))?;
    let srtt = builder.unsigned_integer(u64::from(info.srtt))?;
    let state = encode_sctp_spinfo_state(builder, info.state)?;
    builder.ordered_atom_map(&[
        (Atom::known("$esock_name"), esock_name),
        (Atom::known("address"), address),
        (Atom::known("assoc_id"), assoc_id),
        (Atom::known("cwnd"), cwnd),
        (Atom::known("mtu"), mtu),
        (Atom::known("rto"), rto),
        (Atom::known("srtt"), srtt),
        (Atom::known("state"), state),
    ])
}

fn encode_sctp_send_recv_info_flags<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    flags: u16,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    if (flags & crate::sctp_sys::SCTP_EOF) != 0 {
        let eof = builder.atom(Atom::known("eof"))?;
        list = builder.cons(eof, list)?;
    }
    if (flags & crate::sctp_sys::SCTP_ABORT) != 0 {
        let abort = builder.atom(Atom::known("abort"))?;
        list = builder.cons(abort, list)?;
    }
    if (flags & crate::sctp_sys::SCTP_ADDR_OVER) != 0 {
        let addr_over = builder.atom(Atom::known("addr_over"))?;
        list = builder.cons(addr_over, list)?;
    }
    if (flags & crate::sctp_sys::SCTP_UNORDERED) != 0 {
        let unordered = builder.atom(Atom::known("unordered"))?;
        list = builder.cons(unordered, list)?;
    }
    Ok(list)
}

fn decode_sctp_addr_from_map(value: TermRef<'_>) -> Result<Option<[u8; 128]>, ExceptionSpec> {
    let projected_address = match value.socket_message_address() {
        Ok(dreamvm_term::LexicalSocketField::Value(address)) => address,
        Ok(_) => return Ok(None),
        Err(RegionSetTermProjectionRejection::Allocation) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    let address = match transfer::selected_sendmsg_address(projected_address) {
        Ok(Some(address)) => address,
        Ok(None) => return Ok(None),
        Err(exception) => return Err(exception),
    };
    Ok(Some(sockaddr_to_storage_bytes(&address)))
}

fn get_map_uint(value: TermRef<'_>, key: &'static str) -> Result<Option<u32>, ExceptionSpec> {
    let scalar = value
        .atom_map_scalar(&Atom::known(key), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let Some((None, Some(val))) = scalar else {
        return Ok(None);
    };
    if (0..=u32::MAX as i64).contains(&val) {
        Ok(Some(val as u32))
    } else {
        Ok(None)
    }
}

fn get_map_u16(value: TermRef<'_>, key: &'static str) -> Result<Option<u16>, ExceptionSpec> {
    match get_map_uint(value, key)? {
        Some(val) if val <= u16::MAX as u32 => Ok(Some(val as u16)),
        _ => Ok(None),
    }
}

fn get_map_assoc_id(value: TermRef<'_>, key: &'static str) -> Result<Option<i32>, ExceptionSpec> {
    let scalar = value
        .atom_map_scalar(&Atom::known(key), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let Some((None, Some(val))) = scalar else {
        return Ok(None);
    };
    if val >= i32::MIN as i64 && val <= u32::MAX as i64 {
        Ok(Some(val as u32 as i32))
    } else {
        Ok(None)
    }
}

fn get_map_sctp_flags(value: TermRef<'_>) -> Result<Option<u16>, ExceptionSpec> {
    if let Some(int_val) = get_map_u16(value, "flags")? {
        return Ok(Some(int_val));
    }
    let mut flags: u16 = 0;
    let mut invalid = false;
    let visit_res = value
        .visit_atom_map_list(&Atom::known("flags"), 0, |item| match item {
            LexicalBoundedMapField::Atom(atom) if atom.as_str() == "unordered" => {
                flags |= crate::sctp_sys::SCTP_UNORDERED;
                true
            }
            LexicalBoundedMapField::Atom(atom) if atom.as_str() == "addr_over" => {
                flags |= crate::sctp_sys::SCTP_ADDR_OVER;
                true
            }
            LexicalBoundedMapField::Atom(atom) if atom.as_str() == "abort" => {
                flags |= crate::sctp_sys::SCTP_ABORT;
                true
            }
            LexicalBoundedMapField::Atom(atom) if atom.as_str() == "eof" => {
                flags |= crate::sctp_sys::SCTP_EOF;
                true
            }
            _ => {
                invalid = true;
                false
            }
        })
        .map_err(selected_option_projection_failure)?;
    match visit_res {
        Some(RegionSetListVisit::Proper { .. }) if !invalid => Ok(Some(flags)),
        _ => Ok(None),
    }
}

fn get_map_bool_default(
    value: TermRef<'_>,
    key: &'static str,
    default: bool,
) -> Result<Option<bool>, ExceptionSpec> {
    let scalar = value
        .atom_map_scalar(&Atom::known(key), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    match scalar {
        Some((Some(atom), None)) => {
            if atom.as_str() == "true" {
                Ok(Some(true))
            } else if atom.as_str() == "false" {
                Ok(Some(false))
            } else {
                Ok(None)
            }
        }
        Some(_) => Ok(None),
        None => Ok(Some(default)),
    }
}

pub(super) fn selected_sctp_structured_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    drop(state);

    match number {
        crate::sctp_sys::SCTP_ADAPTATION_LAYER => {
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::SetAdaptation>()];
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::SetAdaptation>(&bytes)
            else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let esock_name = builder.atom(Atom::known("sctp_adaptation_layer"))?;
                let indication = builder.unsigned_integer(u64::from(val.adaptation_ind))?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("$esock_name"), esock_name),
                    (Atom::known("indication"), indication),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_ASSOCINFO => {
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::AssocParams>()];
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::AssocParams>(&bytes) else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let esock_name = builder.atom(Atom::known("sctp_associnfo"))?;
                let asocmaxrxt = builder.unsigned_integer(u64::from(val.asocmaxrxt))?;
                let assoc_id = encode_sctp_assoc_id(builder, val.assoc_id)?;
                let cookie_life = builder.unsigned_integer(u64::from(val.cookie_life))?;
                let local_rwnd = builder.unsigned_integer(u64::from(val.local_rwnd))?;
                let number_peer_destinations =
                    builder.unsigned_integer(u64::from(val.number_peer_destinations))?;
                let peer_rwnd = builder.unsigned_integer(u64::from(val.peer_rwnd))?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("$esock_name"), esock_name),
                    (Atom::known("asocmaxrxt"), asocmaxrxt),
                    (Atom::known("assoc_id"), assoc_id),
                    (Atom::known("cookie_life"), cookie_life),
                    (Atom::known("local_rwnd"), local_rwnd),
                    (
                        Atom::known("number_peer_destinations"),
                        number_peer_destinations,
                    ),
                    (Atom::known("peer_rwnd"), peer_rwnd),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_DEFAULT_SEND_PARAM => {
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::SndRcvInfo>()];
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::SndRcvInfo>(&bytes) else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let esock_name = builder.atom(Atom::known("sctp_send_recv_info"))?;
                let assoc_id = encode_sctp_assoc_id(builder, val.assoc_id)?;
                let context = builder.unsigned_integer(u64::from(val.context))?;
                let cum_tsn = builder.unsigned_integer(u64::from(val.cumtsn))?;
                let flags = encode_sctp_send_recv_info_flags(builder, val.flags)?;
                let ppid = builder.unsigned_integer(u64::from(val.ppid))?;
                let ssn = builder.unsigned_integer(u64::from(val.ssn))?;
                let stream = builder.unsigned_integer(u64::from(val.stream))?;
                let time_to_live = builder.unsigned_integer(u64::from(val.timetolive))?;
                let tsn = builder.unsigned_integer(u64::from(val.tsn))?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("$esock_name"), esock_name),
                    (Atom::known("assoc_id"), assoc_id),
                    (Atom::known("context"), context),
                    (Atom::known("cum_tsn"), cum_tsn),
                    (Atom::known("flags"), flags),
                    (Atom::known("ppid"), ppid),
                    (Atom::known("ssn"), ssn),
                    (Atom::known("stream"), stream),
                    (Atom::known("time_to_live"), time_to_live),
                    (Atom::known("tsn"), tsn),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_GET_ASSOC_STATS => {
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::SctpAssocStats>()];
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::SctpAssocStats>(&bytes)
            else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let esock_name = builder.atom(Atom::known("sctp_assoc_stats"))?;
                let assoc_id = encode_sctp_assoc_id(builder, val.assoc_id)?;
                let gap_ack_recv = builder.unsigned_integer(val.gapcnt)?;
                let in_ctrl_chunks = builder.unsigned_integer(val.ictrlchunks)?;
                let in_dup_chunks = builder.unsigned_integer(val.idupchunks)?;
                let in_ordered_chunks = builder.unsigned_integer(val.iodchunks)?;
                let in_packets = builder.unsigned_integer(val.ipackets)?;
                let in_sacks = builder.unsigned_integer(val.isacks)?;
                let in_unordered_chunks = builder.unsigned_integer(val.iuodchunks)?;
                let max_rto = builder.unsigned_integer(val.maxrto)?;
                let max_rto_addr = encode_sctp_sockaddr(builder, &val.obs_rto_ipaddr)?;
                let out_ctrl_chunks = builder.unsigned_integer(val.octrlchunks)?;
                let out_of_seq_tsns = builder.unsigned_integer(val.outofseqtsns)?;
                let out_ordered_chunks = builder.unsigned_integer(val.oodchunks)?;
                let out_packets = builder.unsigned_integer(val.opackets)?;
                let out_sacks = builder.unsigned_integer(val.osacks)?;
                let out_unordered_chunks = builder.unsigned_integer(val.ouodchunks)?;
                let rtx_chunks = builder.unsigned_integer(val.rtxchunks)?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("$esock_name"), esock_name),
                    (Atom::known("assoc_id"), assoc_id),
                    (Atom::known("gap_ack_recv"), gap_ack_recv),
                    (Atom::known("in_ctrl_chunks"), in_ctrl_chunks),
                    (Atom::known("in_dup_chunks"), in_dup_chunks),
                    (Atom::known("in_ordered_chunks"), in_ordered_chunks),
                    (Atom::known("in_packets"), in_packets),
                    (Atom::known("in_sacks"), in_sacks),
                    (Atom::known("in_unordered_chunks"), in_unordered_chunks),
                    (Atom::known("max_rto"), max_rto),
                    (Atom::known("max_rto_addr"), max_rto_addr),
                    (Atom::known("out_ctrl_chunks"), out_ctrl_chunks),
                    (Atom::known("out_of_seq_tsns"), out_of_seq_tsns),
                    (Atom::known("out_ordered_chunks"), out_ordered_chunks),
                    (Atom::known("out_packets"), out_packets),
                    (Atom::known("out_sacks"), out_sacks),
                    (Atom::known("out_unordered_chunks"), out_unordered_chunks),
                    (Atom::known("rtx_chunks"), rtx_chunks),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_GET_PEER_ADDR_INFO => {
            if args.len() < 5 {
                return selected_socket_raise(call, ExceptionSpec::Badarg);
            }
            let (assoc_id, addr_bytes) = match args.with_term_ref(
                4,
                |eval| -> Result<Option<(i32, [u8; 128])>, ExceptionSpec> {
                    if !matches!(
                        eval.class().map_err(selected_option_projection_failure)?,
                        dreamvm_term::LexicalTermClass::Map { .. }
                    ) {
                        return Ok(None);
                    }
                    let Some(assoc_id) = get_map_assoc_id(eval, "assoc_id")? else {
                        return Ok(None);
                    };
                    let Some(addr) = decode_sctp_addr_from_map(eval)? else {
                        return Ok(None);
                    };
                    Ok(Some((assoc_id, addr)))
                },
            ) {
                Ok(Ok(Some(pair))) => pair,
                Ok(Ok(None)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
                Ok(Err(exception)) => return selected_socket_raise(call, exception),
                Err(BifArgAccessRejection::Projection(
                    RegionSetTermProjectionRejection::Allocation,
                )) => {
                    return selected_socket_raise(call, ExceptionSpec::SystemLimit);
                }
                Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
            let val = crate::sctp_sys::SctpPaddrInfo {
                assoc_id,
                address: addr_bytes,
                ..Default::default()
            };
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::SctpPaddrInfo>()];
            bytes.copy_from_slice(crate::sctp_sys::as_bytes(&val));
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::SctpPaddrInfo>(&bytes)
            else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let map = encode_sctp_paddrinfo(builder, &val)?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_INITMSG => {
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::InitMsg>()];
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::InitMsg>(&bytes) else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let max_attempts = builder.unsigned_integer(u64::from(val.max_attempts))?;
                let max_init_timeo = builder.unsigned_integer(u64::from(val.max_init_timeo))?;
                let max_instreams = builder.unsigned_integer(u64::from(val.max_instreams))?;
                let num_outstreams = builder.unsigned_integer(u64::from(val.num_ostreams))?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("max_attempts"), max_attempts),
                    (Atom::known("max_init_timeo"), max_init_timeo),
                    (Atom::known("max_instreams"), max_instreams),
                    (Atom::known("num_outstreams"), num_outstreams),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        crate::sctp_sys::SCTP_STATUS => {
            let assoc_id = if args.len() >= 5 {
                match args.with_term_ref(4, |eval| -> Result<Option<i32>, ExceptionSpec> {
                    if eval
                        .as_atom()
                        .map_err(selected_option_projection_failure)?
                        .is_some_and(|a| a.as_str() == "undefined")
                    {
                        return Ok(Some(0));
                    }
                    if !matches!(
                        eval.class().map_err(selected_option_projection_failure)?,
                        dreamvm_term::LexicalTermClass::Map { .. }
                    ) {
                        return Err(ExceptionSpec::Badarg);
                    }
                    match get_map_assoc_id(eval, "assoc_id")? {
                        Some(id) => Ok(Some(id)),
                        None => Err(ExceptionSpec::Badarg),
                    }
                }) {
                    Ok(Ok(Some(id))) => id,
                    Ok(Ok(None)) => 0,
                    Ok(Err(exception)) => return selected_socket_raise(call, exception),
                    Err(BifArgAccessRejection::Projection(
                        RegionSetTermProjectionRejection::Allocation,
                    )) => {
                        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
                    }
                    Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
                }
            } else {
                0
            };
            let val = crate::sctp_sys::SctpStatus {
                assoc_id,
                ..Default::default()
            };
            let mut bytes = [0u8; std::mem::size_of::<crate::sctp_sys::SctpStatus>()];
            bytes.copy_from_slice(crate::sctp_sys::as_bytes(&val));
            if let Err(error) = crate::raw_sockopt::raw_getsockopt_into_ordinal(
                slot.primary_fd,
                crate::sctp_sys::IPPROTO_SCTP,
                number,
                &mut bytes,
            ) {
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let Some(val) = crate::sctp_sys::decode::<crate::sctp_sys::SctpStatus>(&bytes) else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            call.return_built(args, &[], move |builder| {
                let esock_name = builder.atom(Atom::known("sctp_status"))?;
                let assoc_id = encode_sctp_assoc_id(builder, val.assoc_id)?;
                let fragmentation_point =
                    builder.unsigned_integer(u64::from(val.fragmentation_point))?;
                let in_streams = builder.unsigned_integer(u64::from(val.instrms))?;
                let out_streams = builder.unsigned_integer(u64::from(val.outstrms))?;
                let pending_data = builder.unsigned_integer(u64::from(val.penddata))?;
                let primary = encode_sctp_paddrinfo(builder, &val.primary)?;
                let rwnd = builder.unsigned_integer(u64::from(val.rwnd))?;
                let state = encode_sctp_sstat_state(builder, val.state)?;
                let unacked_data = builder.unsigned_integer(u64::from(val.unackdata))?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("$esock_name"), esock_name),
                    (Atom::known("assoc_id"), assoc_id),
                    (Atom::known("fragmentation_point"), fragmentation_point),
                    (Atom::known("in_streams"), in_streams),
                    (Atom::known("out_streams"), out_streams),
                    (Atom::known("pending_data"), pending_data),
                    (Atom::known("primary"), primary),
                    (Atom::known("rwnd"), rwnd),
                    (Atom::known("state"), state),
                    (Atom::known("unacked_data"), unacked_data),
                ])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let tuple = builder.tuple(&[ok, map])?;
                builder.select(tuple)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
        }
        _ => selected_open_result(call, args, "invalid", "socket_option"),
    }
}

pub(super) fn selected_sctp_structured_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    if matches!(
        number,
        crate::sctp_sys::SCTP_STATUS
            | crate::sctp_sys::SCTP_GET_ASSOC_STATS
            | crate::sctp_sys::SCTP_GET_PEER_ADDR_INFO
            | crate::sctp_sys::SCTP_RTOINFO
            | crate::sctp_sys::SCTP_PEER_ADDR_PARAMS
    ) {
        return selected_open_result(call, args, "invalid", "socket_option");
    }

    let result = args.with_term_ref(
        3,
        |value| -> Result<Option<socket_setopt_host_selected::HostSetOption>, ExceptionSpec> {
            if !matches!(
                value.class().map_err(selected_option_projection_failure)?,
                dreamvm_term::LexicalTermClass::Map { .. }
            ) {
                return Ok(None);
            }
            let level = crate::sctp_sys::IPPROTO_SCTP;
            match number {
                crate::sctp_sys::SCTP_ADAPTATION_LAYER => {
                    let Some(indication) = get_map_uint(value, "indication")? else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::SetAdaptation {
                        adaptation_ind: indication,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_ASSOCINFO => {
                    let Some(assoc_id) = get_map_assoc_id(value, "assoc_id")? else {
                        return Ok(None);
                    };
                    let Some(asocmaxrxt) = get_map_u16(value, "asocmaxrxt")? else {
                        return Ok(None);
                    };
                    let Some(number_peer_destinations) =
                        get_map_u16(value, "number_peer_destinations")?
                    else {
                        return Ok(None);
                    };
                    let Some(peer_rwnd) = get_map_uint(value, "peer_rwnd")? else {
                        return Ok(None);
                    };
                    let Some(local_rwnd) = get_map_uint(value, "local_rwnd")? else {
                        return Ok(None);
                    };
                    let Some(cookie_life) = get_map_uint(value, "cookie_life")? else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::AssocParams {
                        assoc_id,
                        asocmaxrxt,
                        number_peer_destinations,
                        peer_rwnd,
                        local_rwnd,
                        cookie_life,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_DEFAULT_SEND_PARAM => {
                    let Some(stream) = get_map_u16(value, "stream")? else {
                        return Ok(None);
                    };
                    let Some(flags) = get_map_sctp_flags(value)? else {
                        return Ok(None);
                    };
                    let Some(ppid) = get_map_uint(value, "ppid")? else {
                        return Ok(None);
                    };
                    let Some(context) = get_map_uint(value, "context")? else {
                        return Ok(None);
                    };
                    let Some(time_to_live) = get_map_uint(value, "time_to_live")? else {
                        return Ok(None);
                    };
                    let assoc_id: i32 = match value
                        .atom_map_scalar(&Atom::known("assoc_id"), usize::MAX)
                        .map_err(selected_option_projection_failure)?
                    {
                        None => 0,
                        Some((Some(atom), None)) if atom.as_str() == "undefined" => 0,
                        Some((None, Some(val)))
                            if (i32::MIN as i64..=u32::MAX as i64).contains(&val) =>
                        {
                            val as u32 as i32
                        }
                        _ => return Ok(None),
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::SndRcvInfo {
                        stream,
                        ssn: 0,
                        flags,
                        pad: 0,
                        ppid,
                        context,
                        timetolive: time_to_live,
                        tsn: 0,
                        cumtsn: 0,
                        assoc_id,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_EVENTS => {
                    let Some(data_io) = get_map_bool_default(value, "data_io", true)? else {
                        return Ok(None);
                    };
                    let Some(association) = get_map_bool_default(value, "association", true)?
                    else {
                        return Ok(None);
                    };
                    let Some(address) = get_map_bool_default(value, "address", true)? else {
                        return Ok(None);
                    };
                    let Some(send_failure) = get_map_bool_default(value, "send_failure", true)?
                    else {
                        return Ok(None);
                    };
                    let Some(peer_error) = get_map_bool_default(value, "peer_error", true)? else {
                        return Ok(None);
                    };
                    let Some(shutdown) = get_map_bool_default(value, "shutdown", true)? else {
                        return Ok(None);
                    };
                    let Some(partial_delivery) =
                        get_map_bool_default(value, "partial_delivery", true)?
                    else {
                        return Ok(None);
                    };
                    let Some(adaptation_layer) =
                        get_map_bool_default(value, "adaptation_layer", false)?
                    else {
                        return Ok(None);
                    };
                    let Some(_authentication) =
                        get_map_bool_default(value, "authentication", false)?
                    else {
                        return Ok(None);
                    };
                    let Some(_sender_dry) = get_map_bool_default(value, "sender_dry", false)?
                    else {
                        return Ok(None);
                    };
                    let Some(_stream_reset) = get_map_bool_default(value, "stream_reset", false)?
                    else {
                        return Ok(None);
                    };
                    let Some(_assoc_reset) = get_map_bool_default(value, "assoc_reset", false)?
                    else {
                        return Ok(None);
                    };
                    let Some(_stream_change) = get_map_bool_default(value, "stream_change", false)?
                    else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::EventSubscribe {
                        data_io: if data_io { 1 } else { 0 },
                        association: if association { 1 } else { 0 },
                        address: if address { 1 } else { 0 },
                        send_failure: if send_failure { 1 } else { 0 },
                        peer_error: if peer_error { 1 } else { 0 },
                        shutdown: if shutdown { 1 } else { 0 },
                        partial_delivery: if partial_delivery { 1 } else { 0 },
                        adaptation_layer: if adaptation_layer { 1 } else { 0 },
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_INITMSG => {
                    let Some(num_outstreams) = get_map_u16(value, "num_outstreams")? else {
                        return Ok(None);
                    };
                    let Some(max_instreams) = get_map_u16(value, "max_instreams")? else {
                        return Ok(None);
                    };
                    let Some(max_attempts) = get_map_u16(value, "max_attempts")? else {
                        return Ok(None);
                    };
                    let Some(max_init_timeo) = get_map_u16(value, "max_init_timeo")? else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::InitMsg {
                        num_ostreams: num_outstreams,
                        max_instreams,
                        max_attempts,
                        max_init_timeo,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_PRIMARY_ADDR => {
                    let Some(assoc_id) = get_map_assoc_id(value, "assoc_id")? else {
                        return Ok(None);
                    };
                    let Some(addr_bytes) = decode_sctp_addr_from_map(value)? else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::SctpPrim {
                        assoc_id,
                        addr: addr_bytes,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                crate::sctp_sys::SCTP_SET_PEER_PRIMARY_ADDR => {
                    let Some(assoc_id) = get_map_assoc_id(value, "assoc_id")? else {
                        return Ok(None);
                    };
                    let Some(addr_bytes) = decode_sctp_addr_from_map(value)? else {
                        return Ok(None);
                    };
                    let payload = crate::sctp_sys::as_bytes(&crate::sctp_sys::SctpSetPeerPrim {
                        assoc_id,
                        addr: addr_bytes,
                    })
                    .to_vec();
                    Ok(Some(socket_setopt_host_selected::HostSetOption::Raw {
                        level,
                        number,
                        payload,
                    }))
                }
                _ => Ok(None),
            }
        },
    );
    drop(state);
    match result {
        Ok(Ok(Some(operation))) => socket_setopt_host_selected::start(slot, operation),
        Ok(Ok(None)) => selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_socket_raise(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_structured_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(kind) = selected_structured_option(level, number) else {
        return selected_open_result(call, args, "invalid", "socket_option");
    };
    if kind.0 == "sctp" {
        return selected_sctp_structured_get(call, args, slot, number);
    }
    #[cfg(target_os = "linux")]
    if kind == ("ip", "pktoptions") {
        return selected_pktoptions_get(call, args, slot, level, number);
    }
    let value = if kind == ("socket", "linger") {
        selected_option_host(slot, crate::raw_sockopt::read_linger_ordinal)
            .map(|(onoff, seconds)| SelectedOptionValue::Linger(onoff, seconds))
    } else if kind == ("ip", "multicast_if") {
        selected_option_host(slot, |fd| {
            let mut address = [0u8; 4];
            crate::raw_sockopt::raw_getsockopt_into_ordinal(fd, level, number, &mut address)?;
            Ok(SelectedOptionValue::Ipv4(address))
        })
    } else {
        let supported = matches!(
            kind,
            ("socket", "domain" | "type" | "protocol")
                | ("ip" | "ipv6", "mtu_discover")
                | ("ip", "tos")
                | ("ipv6", "multicast_hops" | "unicast_hops")
        );
        if !supported {
            return selected_open_result(call, args, "invalid", "socket_option");
        }
        selected_option_host(slot, |fd| selected_option_int(fd, level, number)).map(|value| {
            if kind == ("ip", "tos") {
                return SelectedOptionValue::Tos(value);
            }
            let name = match kind {
                ("socket", "domain") => match value {
                    libc::AF_INET => Some("inet"),
                    libc::AF_INET6 => Some("inet6"),
                    libc::AF_UNIX => Some("local"),
                    _ => None,
                },
                ("socket", "type") => match value {
                    libc::SOCK_STREAM => Some("stream"),
                    libc::SOCK_DGRAM => Some("dgram"),
                    libc::SOCK_RAW => Some("raw"),
                    libc::SOCK_SEQPACKET => Some("seqpacket"),
                    _ => None,
                },
                // prim_socket_nif.c::esock_getopt_sock_protocol preserves the
                // AF_LOCAL meaning of SO_PROTOCOL=0 before the BEAM wrapper
                // can interpret zero through its IP protocol name table.
                ("socket", "protocol") if value == 0 && slot.domain == SockDomain::Local => {
                    Some("default")
                }
                ("ip", "mtu_discover") => ip_tos_name(IP_MTU_DISCOVER_MODES, value),
                ("ipv6", "mtu_discover") => ip_tos_name(IPV6_MTU_DISCOVER_MODES, value),
                _ => None,
            };
            name.map(SelectedOptionValue::Atom)
                .unwrap_or(SelectedOptionValue::Integer(i64::from(value)))
        })
    };
    match value {
        Ok(value) => selected_option_return(call, args, value),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

#[cfg(target_os = "linux")]
pub(super) struct SelectedPacketOption {
    level: i32,
    kind: i32,
    data: std::ops::Range<usize>,
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoptions_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let size = slot
        .otp
        .lock()
        .expect("socket otp options poisoned")
        .rctrlsz;
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    }
    bytes.resize(size, 0);
    let length = match crate::raw_sockopt::raw_getsockopt_into_ordinal(
        slot.primary_fd,
        level,
        number,
        &mut bytes,
    ) {
        Ok(length) => length,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    drop(state);
    bytes.truncate(length);
    let mut messages = Vec::new();
    let alignment = std::mem::size_of::<usize>();
    let header_size = std::mem::size_of::<libc::cmsghdr>();
    let data_offset = (header_size + alignment - 1) & !(alignment - 1);
    let mut offset = 0usize;
    while let Some(header) = bytes
        .get(offset..)
        .filter(|header| header.len() >= header_size)
    {
        let Some(length) = header
            .get(..alignment)
            .and_then(|bytes| bytes.try_into().ok())
            .map(usize::from_ne_bytes)
        else {
            break;
        };
        let Some(end) = offset.checked_add(length).filter(|end| *end <= bytes.len()) else {
            break;
        };
        if length < data_offset {
            break;
        }
        let level = i32::from_ne_bytes(
            header[alignment..alignment + 4]
                .try_into()
                .expect("checked Linux cmsghdr"),
        );
        let kind = i32::from_ne_bytes(
            header[alignment + 4..alignment + 8]
                .try_into()
                .expect("checked Linux cmsghdr"),
        );
        if messages.try_reserve(1).is_err() {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        messages.push(SelectedPacketOption {
            level,
            kind,
            data: offset + data_offset..end,
        });
        let Some(next) = end
            .checked_add(alignment - 1)
            .map(|next| next & !(alignment - 1))
        else {
            break;
        };
        offset = next;
    }
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for message in messages.into_iter().rev() {
            let data = &bytes[message.data];
            let level = if message.level == libc::SOL_SOCKET {
                builder.atom(Atom::known("socket"))?
            } else {
                builder.small(i64::from(message.level))?
            };
            let name = selected_pktoption_name(message.level, message.kind);
            let kind = match name {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(message.kind))?,
            };
            let value = selected_pktoption_value(builder, message.level, name, data)?;
            let mut payload = Vec::new();
            payload
                .try_reserve_exact(data.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            payload.extend_from_slice(data);
            let data = builder.binary(payload)?;
            let message = if let Some(value) = value {
                builder.ordered_atom_map(&[
                    (Atom::known("data"), data),
                    (Atom::known("level"), level),
                    (Atom::known("type"), kind),
                    (Atom::known("value"), value),
                ])?
            } else {
                builder.ordered_atom_map(&[
                    (Atom::known("data"), data),
                    (Atom::known("level"), level),
                    (Atom::known("type"), kind),
                ])?
            };
            list = builder.cons(message, list)?;
        }
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, list])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_name(level: i32, kind: i32) -> Option<&'static str> {
    if level == libc::IPPROTO_IP {
        match kind {
            libc::IP_TOS => Some("tos"),
            libc::IP_TTL => Some("ttl"),
            libc::IP_RECVTTL => Some("recvttl"),
            libc::IP_PKTINFO => Some("pktinfo"),
            libc::IP_ORIGDSTADDR => Some("origdstaddr"),
            libc::IP_RECVTOS => Some("recvtos"),
            libc::IP_RECVERR => Some("recverr"),
            _ => None,
        }
    } else if level == libc::IPPROTO_IPV6 {
        match kind {
            libc::IPV6_PKTINFO => Some("pktinfo"),
            libc::IPV6_HOPLIMIT => Some("hoplimit"),
            libc::IPV6_TCLASS => Some("tclass"),
            libc::IPV6_RECVTCLASS => Some("recvtclass"),
            libc::IPV6_RECVERR => Some("recverr"),
            11 => Some("flowinfo"),
            _ => None,
        }
    } else if level == libc::SOL_SOCKET {
        match kind {
            libc::SCM_CREDENTIALS => Some("credentials"),
            libc::SCM_RIGHTS => Some("rights"),
            libc::SCM_TIMESTAMP => Some("timestamp"),
            libc::SCM_TIMESTAMPNS => Some("timestampns"),
            _ => None,
        }
    } else {
        None
    }
}

// The same ancillary semantic codec serves immediate option replies and
// retained receive results. This interface builds facts only, with no source
// projection or ownership callback authority.
#[cfg(target_os = "linux")]
pub(super) trait AncillaryBuilder<'build> {
    type Value;
    fn atom(&mut self, atom: Atom) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn tuple(&mut self, values: &[Self::Value])
    -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn endpoint(
        &mut self,
        endpoint: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
}

#[cfg(target_os = "linux")]
impl<'build> AncillaryBuilder<'build> for NativeBuild<'_, 'build> {
    type Value = NativeBuilt<'build>;

    fn atom(&mut self, value: Atom) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(value)
    }

    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.small(value)
    }

    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.signed_integer(value)
    }

    fn tuple(
        &mut self,
        values: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.tuple(values)
    }

    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.ordered_atom_map(values)
    }

    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.binary(bytes)
    }

    fn endpoint(
        &mut self,
        value: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        selected_endpoint_map(self, value)
    }
}

#[cfg(target_os = "linux")]
impl<'build> AncillaryBuilder<'build> for dreamvm_term::TermBuilder<'build> {
    type Value = dreamvm_term::BuiltTerm<'build>;

    fn atom(&mut self, value: Atom) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(value)
    }

    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.small(value)
    }

    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.signed_integer(value)
    }

    fn tuple(
        &mut self,
        values: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.tuple(values)
    }

    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.ordered_atom_map(values)
    }

    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))
    }

    fn endpoint(
        &mut self,
        value: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        match value {
            SocketEndpoint::Inet(SocketAddr::V4(value)) => {
                let address = crate::selected_build::ip(self, std::net::IpAddr::V4(*value.ip()))?;
                let family = self.atom(Atom::known("inet"))?;
                let port = self.small(i64::from(value.port()))?;
                self.ordered_atom_map(&[
                    (Atom::known("addr"), address),
                    (Atom::known("family"), family),
                    (Atom::known("port"), port),
                ])
            }
            SocketEndpoint::Inet(SocketAddr::V6(value)) => {
                let address = crate::selected_build::ip(self, std::net::IpAddr::V6(*value.ip()))?;
                let family = self.atom(Atom::known("inet6"))?;
                let port = self.small(i64::from(value.port()))?;
                let flow = self.small(i64::from(value.flowinfo()))?;
                let scope = self.small(i64::from(value.scope_id()))?;
                self.ordered_atom_map(&[
                    (Atom::known("addr"), address),
                    (Atom::known("family"), family),
                    (Atom::known("flowinfo"), flow),
                    (Atom::known("port"), port),
                    (Atom::known("scope_id"), scope),
                ])
            }
            SocketEndpoint::Local(path) => {
                let family = self.atom(Atom::known("local"))?;
                let path = self.binary(dreamvm_term::OwnedBinaryBytes::from_vec(path))?;
                self.ordered_atom_map(&[
                    (Atom::known("family"), family),
                    (Atom::known("path"), path),
                ])
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_ipv4<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let a = builder.small(i64::from(bytes[0]))?;
    let b = builder.small(i64::from(bytes[1]))?;
    let c = builder.small(i64::from(bytes[2]))?;
    let d = builder.small(i64::from(bytes[3]))?;
    builder.tuple(&[a, b, c, d])
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_value<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    level: i32,
    name: Option<&str>,
    data: &[u8],
) -> Result<Option<B::Value>, RegionSetTermBuildRejection> {
    let value = match (level, name) {
        (libc::IPPROTO_IP, Some("tos" | "recvtos")) if !data.is_empty() => {
            let value = i32::from(data[0]);
            let native = builder.small(i64::from(value))?;
            let dscp = (value & 0xfc) >> 2;
            let dscp = match ip_tos_name(IP_TOS_DSCP_CODES, dscp) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(dscp))?,
            };
            let precedence = (value & 0xe0) >> 5;
            let precedence = match ip_tos_name(IP_TOS_PRECEDENCE_CODES, precedence) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(precedence))?,
            };
            let tos = (value & 0x1e) >> 1;
            let tos = match ip_tos_name(IP_TOS_LEGACY_CODES, tos) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(tos))?,
            };
            let tos = builder.ordered_atom_map(&[
                (Atom::known("precedence"), precedence),
                (Atom::known("tos"), tos),
            ])?;
            builder.ordered_atom_map(&[
                (Atom::known("dscp"), dscp),
                (Atom::known("native"), native),
                (Atom::known("tos"), tos),
            ])?
        }
        (libc::IPPROTO_IP, Some("recvttl")) if !data.is_empty() => {
            builder.small(i64::from(data[0]))?
        }
        (libc::IPPROTO_IP, Some("ttl"))
        | (libc::IPPROTO_IPV6, Some("hoplimit" | "tclass" | "recvtclass" | "flowinfo"))
            if data.len() >= 4 =>
        {
            builder.small(i64::from(i32::from_ne_bytes(
                data[..4].try_into().expect("checked C int"),
            )))?
        }
        (libc::IPPROTO_IP, Some("pktinfo")) if data.len() >= 12 => {
            let ifindex = builder.signed_integer(i64::from(u32::from_ne_bytes(
                data[..4].try_into().expect("checked pktinfo"),
            )))?;
            let spec_dst = selected_pktoption_ipv4(builder, &data[4..8])?;
            let addr = selected_pktoption_ipv4(builder, &data[8..12])?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("ifindex"), ifindex),
                (Atom::known("spec_dst"), spec_dst),
            ])?
        }
        (libc::IPPROTO_IPV6, Some("pktinfo")) if data.len() >= 20 => {
            let segments = [
                builder.small(i64::from(u16::from_be_bytes([data[0], data[1]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[2], data[3]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[4], data[5]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[6], data[7]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[8], data[9]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[10], data[11]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[12], data[13]])))?,
                builder.small(i64::from(u16::from_be_bytes([data[14], data[15]])))?,
            ];
            let addr = builder.tuple(&segments)?;
            let ifindex = builder.signed_integer(i64::from(u32::from_ne_bytes(
                data[16..20].try_into().expect("checked pktinfo"),
            )))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("ifindex"), ifindex),
            ])?
        }
        (libc::IPPROTO_IP, Some("origdstaddr")) => {
            return selected_pktoption_sockaddr(builder, data).map(Some);
        }
        (libc::IPPROTO_IP | libc::IPPROTO_IPV6, Some("recverr")) if data.len() >= 16 => {
            selected_pktoption_recverr(builder, data)?
        }
        (libc::SOL_SOCKET, Some("timestamp" | "timestampns"))
            if data.len() >= 2 * std::mem::size_of::<libc::c_long>() =>
        {
            let width = std::mem::size_of::<libc::c_long>();
            let seconds =
                libc::c_long::from_ne_bytes(data[..width].try_into().expect("checked time field"));
            let fraction = libc::c_long::from_ne_bytes(
                data[width..2 * width]
                    .try_into()
                    .expect("checked time field"),
            );
            let seconds = builder.signed_integer(seconds as i64)?;
            let fraction = builder.signed_integer(fraction as i64)?;
            let key = if name == Some("timestamp") {
                "usec"
            } else {
                "nsec"
            };
            if name == Some("timestamp") {
                builder.ordered_atom_map(&[
                    (Atom::known("sec"), seconds),
                    (Atom::known(key), fraction),
                ])?
            } else {
                builder.ordered_atom_map(&[
                    (Atom::known(key), fraction),
                    (Atom::known("sec"), seconds),
                ])?
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_binary<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    copy.extend_from_slice(bytes);
    builder.binary(copy)
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_sockaddr<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    if bytes.len() < 2 {
        return selected_pktoption_binary(builder, bytes);
    }
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
    match i32::from(family) {
        libc::AF_INET if bytes.len() >= 16 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let address = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
            builder.endpoint(SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                address, port,
            ))))
        }
        libc::AF_INET6 if bytes.len() >= 28 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let flowinfo = u32::from_ne_bytes(bytes[4..8].try_into().expect("checked sockaddr"));
            let address =
                Ipv6Addr::from(<[u8; 16]>::try_from(&bytes[8..24]).expect("checked sockaddr"));
            let scope = u32::from_ne_bytes(bytes[24..28].try_into().expect("checked sockaddr"));
            builder.endpoint(SocketEndpoint::Inet(SocketAddr::V6(SocketAddrV6::new(
                address, port, flowinfo, scope,
            ))))
        }
        libc::AF_INET | libc::AF_INET6 => {
            let family = builder.atom(Atom::known(if i32::from(family) == libc::AF_INET {
                "inet"
            } else {
                "inet6"
            }))?;
            let addr = selected_pktoption_binary(builder, &bytes[2..])?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])
        }
        libc::AF_UNIX => {
            let mut path = &bytes[2..];
            if path.first() != Some(&0) {
                path = &path[..path
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(path.len())];
            }
            let path = selected_pktoption_binary(builder, path)?;
            let family = builder.atom(Atom::known("local"))?;
            builder
                .ordered_atom_map(&[(Atom::known("family"), family), (Atom::known("path"), path)])
        }
        _ => {
            let family = if i32::from(family) == libc::AF_UNSPEC {
                builder.atom(Atom::known("unspec"))?
            } else {
                builder.small(i64::from(family))?
            };
            let addr = selected_pktoption_binary(builder, &bytes[2..])?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn selected_pktoption_recverr<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    data: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let errno = u32::from_ne_bytes(data[..4].try_into().expect("checked extended error"));
    let error = builder.atom(Atom::known(io_reason(&io::Error::from_raw_os_error(
        errno as i32,
    ))))?;
    let origin_number = data[4];
    let origin = match origin_number {
        0 => Some("none"),
        1 => Some("local"),
        2 => Some("icmp"),
        3 => Some("icmp6"),
        4 => Some("txstatus"),
        5 => Some("zerocopy"),
        6 => Some("txtime"),
        _ => None,
    };
    let origin = match origin {
        Some(origin) => builder.atom(Atom::known(origin))?,
        None => builder.small(i64::from(origin_number))?,
    };
    let type_number = data[5];
    let code_number = data[6];
    let kind = match (origin_number, type_number) {
        (2, 3) | (3, 1) => Some("dest_unreach"),
        (2, 11) | (3, 3) => Some("time_exceeded"),
        (3, 2) => Some("pkt_toobig"),
        _ => None,
    };
    let code = match (origin_number, type_number, code_number) {
        (2, 3, 0) => Some("net_unreach"),
        (2, 3, 1) => Some("host_unreach"),
        (2, 3, 3) => Some("port_unreach"),
        (2, 3, 4) => Some("frag_needed"),
        (2, 3, 6) => Some("net_unknown"),
        (2, 3, 7) => Some("host_unknown"),
        (3, 1, 0) => Some("noroute"),
        (3, 1, 1) => Some("adm_prohibited"),
        (3, 1, 2) => Some("not_neighbour"),
        (3, 1, 3) => Some("addr_unreach"),
        (3, 1, 4) => Some("port_unreach"),
        (3, 1, 5) => Some("policy_fail"),
        (3, 1, 6) => Some("reject_route"),
        _ => None,
    };
    let kind = match kind {
        Some(kind) => builder.atom(Atom::known(kind))?,
        None => builder.small(i64::from(type_number))?,
    };
    let code = match code {
        Some(code) => builder.atom(Atom::known(code))?,
        None => builder.small(i64::from(code_number))?,
    };
    let info = builder.signed_integer(i64::from(u32::from_ne_bytes(
        data[8..12].try_into().expect("checked extended error"),
    )))?;
    let value = builder.signed_integer(i64::from(u32::from_ne_bytes(
        data[12..16].try_into().expect("checked extended error"),
    )))?;
    if data.len() > 16 {
        let offender = selected_pktoption_sockaddr(builder, &data[16..])?;
        builder.ordered_atom_map(&[
            (Atom::known("code"), code),
            (Atom::known("data"), value),
            (Atom::known("error"), error),
            (Atom::known("info"), info),
            (Atom::known("offender"), offender),
            (Atom::known("origin"), origin),
            (Atom::known("type"), kind),
        ])
    } else {
        builder.ordered_atom_map(&[
            (Atom::known("code"), code),
            (Atom::known("data"), value),
            (Atom::known("error"), error),
            (Atom::known("info"), info),
            (Atom::known("origin"), origin),
            (Atom::known("type"), kind),
        ])
    }
}

pub(super) fn selected_linger_payload(
    value: TermRef<'_>,
) -> Result<Option<(bool, i32)>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "abort")
    {
        return Ok(Some((true, 0)));
    }
    if !matches!(
        value.class().map_err(selected_option_projection_failure)?,
        dreamvm_term::LexicalTermClass::Map { .. }
    ) {
        return Ok(None);
    }
    let onoff = value
        .atom_map_scalar(&Atom::known("onoff"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let seconds = value
        .atom_map_scalar(&Atom::known("linger"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let Some((Some(onoff), _)) = onoff else {
        return Ok(None);
    };
    let onoff = match onoff.as_str() {
        "true" => true,
        "false" => false,
        _ => return Ok(None),
    };
    let Some(seconds) = seconds
        .and_then(|(_, seconds)| seconds)
        .and_then(|seconds| i32::try_from(seconds).ok())
    else {
        return Ok(None);
    };
    Ok((seconds >= 0).then_some((onoff, seconds)))
}

pub(super) fn selected_ipv4_option_address(
    value: TermRef<'_>,
) -> Result<Option<[u8; 4]>, ExceptionSpec> {
    if let Some(atom) = value
        .as_atom()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(match atom.as_str() {
            "any" => Some([0, 0, 0, 0]),
            "loopback" => Some([127, 0, 0, 1]),
            "broadcast" => Some([255, 255, 255, 255]),
            _ => None,
        });
    }
    if value
        .tuple_arity()
        .map_err(selected_option_projection_failure)?
        != Some(4)
    {
        return Ok(None);
    }
    let mut address = [0u8; 4];
    for (index, byte) in address.iter_mut().enumerate() {
        let Some(integer) = value
            .with_tuple_element(index, |field| field.integer_sign_magnitude())
            .map_err(selected_option_projection_failure)?
        else {
            return Ok(None);
        };
        let RegionSetIntegerSignMagnitude::Nonnegative(integer) =
            integer.map_err(selected_option_projection_failure)?
        else {
            return Ok(None);
        };
        let Ok(integer) = u8::try_from(integer) else {
            return Ok(None);
        };
        *byte = integer;
    }
    Ok(Some(address))
}

#[cfg(target_os = "linux")]
pub(super) struct SelectedIpv4Membership {
    pub(super) multiaddr: [u8; 4],
    pub(super) interface: [u8; 4],
    pub(super) sourceaddr: Option<[u8; 4]>,
}

#[cfg(target_os = "linux")]
pub(super) fn selected_ipv4_membership(
    value: TermRef<'_>,
    source: bool,
) -> Result<Option<SelectedIpv4Membership>, ExceptionSpec> {
    let pairs = match value
        .bounded_map_pairs(usize::MAX, 4)
        .map_err(selected_option_projection_failure)?
    {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let address = |name| -> Option<[u8; 4]> {
        match selected_ioctl_map_value(&pairs, name)? {
            LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                "any" => Some([0, 0, 0, 0]),
                "loopback" => Some([127, 0, 0, 1]),
                "broadcast" => Some([255, 255, 255, 255]),
                _ => None,
            },
            LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 4 => {
                let mut bytes = [0u8; 4];
                for (byte, part) in bytes.iter_mut().zip(parts.iter()) {
                    *byte = u8::try_from(*part).ok()?;
                }
                Some(bytes)
            }
            _ => None,
        }
    };
    let Some(multiaddr) = address("multiaddr") else {
        return Ok(None);
    };
    let Some(interface) = address("interface") else {
        return Ok(None);
    };
    let sourceaddr = if source {
        let Some(sourceaddr) = address("sourceaddr") else {
            return Ok(None);
        };
        Some(sourceaddr)
    } else {
        None
    };
    Ok(Some(SelectedIpv4Membership {
        multiaddr,
        interface,
        sourceaddr,
    }))
}

#[cfg(target_os = "linux")]
pub(super) fn selected_ipv6_membership(
    value: TermRef<'_>,
) -> Result<Option<[u8; 20]>, ExceptionSpec> {
    let pairs = match value
        .bounded_map_pairs(usize::MAX, 8)
        .map_err(selected_option_projection_failure)?
    {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let mut payload = [0u8; 20];
    match selected_ioctl_map_value(&pairs, "multiaddr") {
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "any" => {}
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "loopback" => {
            payload[15] = 1;
        }
        Some(LexicalBoundedMapField::SmallTuple(parts)) if parts.len() == 8 => {
            for (bytes, part) in payload[..16]
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(parts.iter())
            {
                let Ok(part) = u16::try_from(*part) else {
                    return Ok(None);
                };
                bytes.copy_from_slice(&part.to_be_bytes());
            }
        }
        _ => return Ok(None),
    }
    let Some(LexicalBoundedMapField::Small(interface)) =
        selected_ioctl_map_value(&pairs, "interface")
    else {
        return Ok(None);
    };
    let Ok(interface) = u32::try_from(*interface) else {
        return Ok(None);
    };
    // Linux ipv6_mreq has the network-order address followed by native u32.
    payload[16..].copy_from_slice(&interface.to_ne_bytes());
    Ok(Some(payload))
}

#[cfg(target_os = "linux")]
pub(super) enum SelectedIpv4Filter {
    Null,
    Payload(Vec<u8>),
}

#[cfg(target_os = "linux")]
pub(super) fn selected_ipv4_filter(
    value: TermRef<'_>,
) -> Result<Option<SelectedIpv4Filter>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "null")
    {
        return Ok(Some(SelectedIpv4Filter::Null));
    }
    let Some(addresses) = selected_ipv4_membership(value, false)? else {
        return Ok(None);
    };
    let mode = value
        .atom_map_scalar(&Atom::known("mode"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let mode = match mode.and_then(|(atom, _)| atom).as_ref().map(Atom::as_str) {
        Some("include") => 1u32,
        Some("exclude") => 0u32,
        _ => return Ok(None),
    };
    let mut sources = Vec::new();
    let mut failure = None;
    let outcome = value
        .visit_atom_map_list(&Atom::known("slist"), 4, |field| {
            let address = match field {
                LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                    "any" => [0, 0, 0, 0],
                    "loopback" => [127, 0, 0, 1],
                    "broadcast" => [255, 255, 255, 255],
                    _ => return false,
                },
                LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 4 => {
                    let mut bytes = [0u8; 4];
                    for (byte, part) in bytes.iter_mut().zip(parts.iter()) {
                        let Ok(part) = u8::try_from(*part) else {
                            return false;
                        };
                        *byte = part;
                    }
                    bytes
                }
                _ => return false,
            };
            if sources.try_reserve(1).is_err() {
                failure = Some(ExceptionSpec::SystemLimit);
                return false;
            }
            sources.push(address);
            true
        })
        .map_err(selected_option_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(
        outcome,
        Some(dreamvm_term::RegionSetListVisit::Proper { .. })
    ) {
        return Ok(None);
    }
    let count = u32::try_from(sources.len()).map_err(|_| ExceptionSpec::SystemLimit)?;
    let length = sources
        .len()
        .checked_mul(4)
        .and_then(|length| length.checked_add(16))
        .ok_or(ExceptionSpec::SystemLimit)?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    payload.extend_from_slice(&addresses.multiaddr);
    payload.extend_from_slice(&addresses.interface);
    payload.extend_from_slice(&mode.to_ne_bytes());
    payload.extend_from_slice(&count.to_ne_bytes());
    for source in sources {
        payload.extend_from_slice(&source);
    }
    Ok(Some(SelectedIpv4Filter::Payload(payload)))
}

pub(super) fn selected_named_int_payload(
    value: TermRef<'_>,
    kind: (&str, &str),
) -> Result<Option<i32>, ExceptionSpec> {
    if kind == ("ip", "tos")
        && matches!(
            value.class().map_err(selected_option_projection_failure)?,
            dreamvm_term::LexicalTermClass::Map { .. }
        )
    {
        let precedence = value
            .atom_map_scalar(&Atom::known("precedence"), usize::MAX)
            .map_err(selected_option_projection_failure)?;
        let tos = value
            .atom_map_scalar(&Atom::known("tos"), usize::MAX)
            .map_err(selected_option_projection_failure)?;
        let decode = |field: Option<(Option<Atom>, Option<i64>)>, codes: &[(&str, i32)]| {
            let (atom, integer) = field?;
            if let Some(atom) = atom {
                ip_tos_code(codes, atom.as_str())
            } else {
                integer
                    .and_then(|integer| u32::try_from(integer).ok())
                    .map(|integer| i32::from(integer as u8))
            }
        };
        let Some(precedence) = decode(precedence, IP_TOS_PRECEDENCE_CODES) else {
            return Ok(None);
        };
        let Some(tos) = decode(tos, IP_TOS_LEGACY_CODES) else {
            return Ok(None);
        };
        // OTP truncates numeric map fields to unsigned char before masking.
        return Ok(Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e)));
    }
    let atom = value
        .as_atom()
        .map_err(selected_option_projection_failure)?;
    if let Some(atom) = atom {
        return Ok(match kind {
            ("ip", "tos") if !cfg!(windows) => ip_tos_code(IP_TOS_LEGACY_CODES, atom.as_str())
                .filter(|_| atom.as_str() != "default")
                .map(|value| value << 1)
                .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, atom.as_str()).map(|value| value << 2)),
            ("ip", "mtu_discover") => ip_tos_code(IP_MTU_DISCOVER_MODES, atom.as_str()),
            ("ipv6", "mtu_discover") => ip_tos_code(IPV6_MTU_DISCOVER_MODES, atom.as_str()),
            ("ipv6", "addrform") => match atom.as_str() {
                "inet" => Some(libc::AF_INET),
                "inet6" => Some(libc::AF_INET6),
                "local" => Some(libc::AF_UNIX),
                "unspec" => Some(libc::AF_UNSPEC),
                _ => None,
            },
            ("ipv6", "multicast_hops" | "unicast_hops") if atom.as_str() == "default" => Some(-1),
            _ => None,
        });
    }
    let integer = match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => i32::try_from(value).ok(),
        RegionSetIntegerSignMagnitude::Negative(value) => i64::try_from(value)
            .ok()
            .and_then(i64::checked_neg)
            .and_then(|value| i32::try_from(value).ok()),
        _ => None,
    };
    Ok(integer.filter(|integer| {
        kind.1 != "multicast_hops" && kind.1 != "unicast_hops" || (0..=255).contains(integer)
    }))
}

pub(super) fn selected_structured_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(kind) = selected_structured_option(level, number) else {
        return selected_open_result(call, args, "invalid", "socket_option");
    };
    if kind.0 == "sctp" {
        return selected_sctp_structured_set(call, args, slot, number);
    }
    if !matches!(
        kind,
        ("socket", "linger")
            | ("ip" | "ipv6", "mtu_discover")
            | ("ipv6", "addrform")
            | ("ip", "tos")
            | ("ip", "multicast_if")
            | ("ip", "msfilter")
            | (
                "ip",
                "add_membership"
                    | "drop_membership"
                    | "add_source_membership"
                    | "drop_source_membership"
                    | "block_source"
                    | "unblock_source"
            )
            | (
                "ipv6",
                "multicast_hops" | "unicast_hops" | "add_membership" | "drop_membership"
            )
    ) {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let result = args.with_term_ref(
        3,
        |value| -> Result<Option<socket_setopt_host_selected::HostSetOption>, ExceptionSpec> {
            #[cfg(target_os = "linux")]
            if kind == ("ip", "msfilter") {
                return Ok(selected_ipv4_filter(value)?
                    .map(socket_setopt_host_selected::HostSetOption::Ipv4Filter));
            }
            #[cfg(target_os = "linux")]
            if matches!(
                kind,
                (
                    "ip",
                    "add_membership"
                        | "drop_membership"
                        | "add_source_membership"
                        | "drop_source_membership"
                        | "block_source"
                        | "unblock_source"
                )
            ) {
                let source = !matches!(kind.1, "add_membership" | "drop_membership");
                return Ok(selected_ipv4_membership(value, source)?.map(|request| {
                    socket_setopt_host_selected::HostSetOption::Ipv4Membership { number, request }
                }));
            }
            #[cfg(target_os = "linux")]
            if matches!(kind, ("ipv6", "add_membership" | "drop_membership")) {
                return Ok(selected_ipv6_membership(value)?.map(|payload| {
                    socket_setopt_host_selected::HostSetOption::Ipv6Membership {
                        level,
                        number,
                        payload,
                    }
                }));
            }
            if kind == ("socket", "linger") {
                Ok(selected_linger_payload(value)?.map(|(onoff, seconds)| {
                    socket_setopt_host_selected::HostSetOption::Linger { onoff, seconds }
                }))
            } else if kind == ("ip", "multicast_if") {
                Ok(selected_ipv4_option_address(value)?.map(|address| {
                    socket_setopt_host_selected::HostSetOption::Ipv4Address {
                        level,
                        number,
                        address,
                    }
                }))
            } else {
                Ok(selected_named_int_payload(value, kind)?.map(|value| {
                    socket_setopt_host_selected::HostSetOption::Integer {
                        level,
                        number,
                        value,
                    }
                }))
            }
        },
    );
    drop(state);
    match result {
        Ok(Ok(Some(operation))) => socket_setopt_host_selected::start(slot, operation),
        Ok(Ok(None)) => selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_socket_raise(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_native_invalid_value<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let invalid = builder.atom(Atom::known("invalid"))?;
        let value = builder.atom(Atom::known("value"))?;
        let reason = builder.tuple(&[invalid, value])?;
        let error = builder.atom(Atom::known("error"))?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_native_payload(
    value: TermRef<'_>,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let Some(binary) = selected_native_binary(value)? {
        return Ok(Some(binary));
    }
    if let Some(integer) = selected_option_payload(value, OptShape::Int)? {
        return Ok(Some(integer));
    }
    selected_option_payload(value, OptShape::Bool)
}

pub(super) fn selected_native_binary(value: TermRef<'_>) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let Some(binary) = value
        .as_binary_bytes()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(Some(binary));
    }
    // OTP's GET_BIN also accepts nested iolists and binary improper tails.
    // Walk under the lexical owner; only initialized bytes leave this call.
    let mut bytes = Vec::new();
    let mut failure = None;
    let mut invalid = false;
    let visit = value
        .walk_selected(|event| {
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return RegionSetTermWalkControl::Skip;
            };
            let binary = value.with_binary_bytes(|part| {
                bytes
                    .try_reserve(part.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(part);
                Ok::<(), ExceptionSpec>(())
            });
            match binary {
                Ok(Some(Ok(()))) => return RegionSetTermWalkControl::Skip,
                Ok(Some(Err(error))) => failure = Some(error),
                Err(error) => failure = Some(selected_option_projection_failure(error)),
                Ok(None) => {
                    if value.is_nil() {
                        return RegionSetTermWalkControl::Skip;
                    }
                    if let Some(byte) = value.as_small() {
                        if matches!(edge, RegionSetTermWalkEdge::ListHead)
                            && let Ok(byte) = u8::try_from(byte)
                        {
                            if bytes.try_reserve(1).is_err() {
                                failure = Some(ExceptionSpec::SystemLimit);
                            } else {
                                bytes.push(byte);
                                return RegionSetTermWalkControl::Skip;
                            }
                        } else {
                            invalid = true;
                        }
                    } else {
                        match value.with_cons(|_, _| ()) {
                            Ok(Some(())) => return RegionSetTermWalkControl::ListCell,
                            Ok(None) => invalid = true,
                            Err(error) => failure = Some(selected_option_projection_failure(error)),
                        }
                    }
                }
            }
            RegionSetTermWalkControl::Stop
        })
        .map_err(selected_option_projection_failure)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if invalid || !matches!(visit, RegionSetTermWalkVisit::Complete { .. }) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub(super) fn selected_native_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let payload = match args.with_term_ref(3, selected_native_payload) {
        Ok(Ok(Some(payload))) => payload,
        Ok(Ok(None)) => return selected_native_invalid_value(call, args),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    drop(state);
    socket_setopt_host_selected::start(
        slot,
        socket_setopt_host_selected::HostSetOption::Raw {
            level,
            number,
            payload,
        },
    )
}

pub(super) enum SelectedNativeRead {
    Integer,
    Boolean,
    Binary(Vec<u8>),
}

pub(super) fn selected_native_read_spec(
    value: TermRef<'_>,
) -> Result<Option<SelectedNativeRead>, ExceptionSpec> {
    if let Some(atom) = value
        .as_atom()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(match atom.as_str() {
            "integer" => Some(SelectedNativeRead::Integer),
            "boolean" => Some(SelectedNativeRead::Boolean),
            _ => None,
        });
    }
    if let Some(binary) = value
        .as_binary_bytes()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(Some(SelectedNativeRead::Binary(binary)));
    }
    let size = match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        RegionSetIntegerSignMagnitude::Nonnegative(size) => i32::try_from(size).ok(),
        RegionSetIntegerSignMagnitude::Negative(size) => i64::try_from(size)
            .ok()
            .and_then(i64::checked_neg)
            .and_then(|size| i32::try_from(size).ok()),
        _ => None,
    };
    let Some(size) = size else {
        return Ok(None);
    };
    // OTP converts GET_INT to socklen_t and verifies a round trip back to int.
    // Keep that width conversion before the fallible host buffer reservation.
    let native_size = size as libc::socklen_t;
    if native_size as i32 != size {
        return Ok(None);
    }
    let size = usize::try_from(native_size).map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut binary = Vec::new();
    binary
        .try_reserve_exact(size)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    binary.resize(size, 0);
    Ok(Some(SelectedNativeRead::Binary(binary)))
}

/// OTP's native getter carries a sized or seeded byte buffer, or one scalar
/// codec. Only host bytes are captured across destination construction.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_getopt",
    arity = 5,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_getopt_5_selected<'call>(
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
    let number = match selected_socket_option_number(args, 2) {
        Ok(Some(number)) => number,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_option_level(args) {
        Ok(SelectedOptionLevel::Native(level)) => level,
        Ok(SelectedOptionLevel::IntegerRange) => {
            return selected_socket_integer_range(call, args, 1);
        }
        Ok(SelectedOptionLevel::Otp) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let native = match selected_socket_atom_arg(args, 3) {
        Ok(kind) => kind.is_some_and(|kind| kind.as_str() == "native"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if !native {
        return selected_plain_get(call, args, &slot, level, number);
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let spec = match args.with_term_ref(4, selected_native_read_spec) {
        Ok(Ok(Some(spec))) => spec,
        Ok(Ok(None)) => return selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let result = match spec {
        SelectedNativeRead::Integer => selected_option_int(slot.primary_fd, level, number)
            .map(|value| SelectedOptionValue::Integer(i64::from(value))),
        SelectedNativeRead::Boolean => selected_option_int(slot.primary_fd, level, number)
            .map(|value| SelectedOptionValue::Bool(value != 0)),
        SelectedNativeRead::Binary(mut binary) => crate::raw_sockopt::raw_getsockopt_into_ordinal(
            slot.primary_fd,
            level,
            number,
            &mut binary,
        )
        .map(|length| {
            binary.truncate(length);
            SelectedOptionValue::Binary(binary)
        }),
    };
    drop(state);
    match result {
        Ok(value) => selected_option_return(call, args, value),
        Err(error) => selected_open_result(call, args, "error", io_reason(&error)),
    }
}

pub(super) fn selected_plain_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(option) = selected_plain_option(level, number) else {
        return selected_structured_set(call, args, slot, level, number);
    };
    if option.access == OptAccess::ReadOnly {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let operation = match args.with_term_ref(3, |value| match option.shape {
        OptShape::Str { max, .. } => {
            let payload = selected_option_string(value, max)?;
            Ok(
                payload.map(|payload| socket_setopt_host_selected::HostSetOption::Raw {
                    level,
                    number,
                    payload,
                }),
            )
        }
        OptShape::Bool => {
            let atom = value
                .as_atom()
                .map_err(selected_option_projection_failure)?;
            let value = match atom {
                Some(atom) if atom.as_str() == "true" => 1,
                Some(atom) if atom.as_str() == "false" => 0,
                _ => return Ok(None),
            };
            Ok(Some(socket_setopt_host_selected::HostSetOption::Integer {
                level,
                number,
                value,
            }))
        }
        OptShape::Int => {
            let integer = match value
                .integer_sign_magnitude()
                .map_err(selected_option_projection_failure)?
            {
                RegionSetIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
                RegionSetIntegerSignMagnitude::Negative(value) => {
                    i64::try_from(value).ok().and_then(i64::checked_neg)
                }
                _ => None,
            };
            let Some(value) = integer.and_then(|i| i32::try_from(i).ok()) else {
                return Ok(None);
            };
            Ok(Some(socket_setopt_host_selected::HostSetOption::Integer {
                level,
                number,
                value,
            }))
        }
        OptShape::Uint => {
            let integer = match value
                .integer_sign_magnitude()
                .map_err(selected_option_projection_failure)?
            {
                RegionSetIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
                RegionSetIntegerSignMagnitude::Negative(value) => {
                    i64::try_from(value).ok().and_then(i64::checked_neg)
                }
                _ => None,
            };
            let Some(integer) = integer.and_then(|i| u32::try_from(i).ok()) else {
                return Ok(None);
            };
            let value = i32::from_ne_bytes(integer.to_ne_bytes());
            Ok(Some(socket_setopt_host_selected::HostSetOption::Integer {
                level,
                number,
                value,
            }))
        }
    }) {
        Ok(Ok(Some(operation))) => operation,
        Ok(Ok(None)) => return selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    drop(state);
    socket_setopt_host_selected::start(slot, operation)
}

/// The OTP wrapper passes the descriptor-local `rcvbuf` option as level
/// `otp`, number 1004, native flag zero. Installing `ok` before mutation
/// keeps a failed result terminal from changing the listener's option state.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_setopt",
    arity = 5,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_setopt_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    socket_options_selected::set(call, args)
}

/// Read the same descriptor-local pair under the owner, then construct
/// `{ok, Size | {Reads, Size}}` in the caller's selected destination.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_getopt",
    arity = 3,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_getopt_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    socket_options_selected::get(call, args)
}
