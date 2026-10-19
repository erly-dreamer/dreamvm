//! One-message receive with retained host facts and the socket's read FIFO.

use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{BuiltTerm, OwnedBinaryBytes, TermBuilder};

struct Reservation {
    slot: Arc<Slot>,
    registration: Option<Arc<SelectRegistration>>,
    key: Option<RefKey>,
    retained: bool,
}

impl Reservation {
    fn release(&mut self) {
        let Some(registration) = &self.registration else {
            return;
        };
        let retired = {
            let mut queue = self.slot.read_queue.lock().expect("read queue poisoned");
            let mut pending = self
                .slot
                .pending_recv
                .lock()
                .expect("pending receive poisoned");
            if queue.current != self.key
                || self
                    .key
                    .and_then(|key| pending.get(&key))
                    .is_none_or(|actual| !Arc::ptr_eq(actual, registration))
            {
                return;
            }
            let retired = self.key.and_then(|key| pending.remove(&key));
            promote_operation(&mut queue, &pending);
            retired
        };
        if let Some(retired) = retired {
            cancel_select_registration(&retired);
        }
    }

    fn abort(&mut self, reason: &'static str) {
        let (current, mut waiting, mut pending) = {
            let mut queue = self.slot.read_queue.lock().expect("read queue poisoned");
            let mut pending = self
                .slot
                .pending_recv
                .lock()
                .expect("pending receive poisoned");
            let Some(registration) = &self.registration else {
                return;
            };
            if queue.current != self.key
                || self
                    .key
                    .and_then(|key| pending.get(&key))
                    .is_none_or(|actual| !Arc::ptr_eq(actual, registration))
            {
                return;
            }
            let current = self.key.and_then(|key| pending.remove(&key));
            queue.current = None;
            (
                current,
                std::mem::take(&mut queue.waiting),
                std::mem::take(&mut *pending),
            )
        };
        if let Some(current) = current {
            cancel_select_registration(&current);
        }
        let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno is an atom");
        while let Some(key) = waiting.pop_front() {
            if let Some(registration) = pending.remove(&key) {
                cancel_select_registration(&registration);
                publish_select_notification(
                    &registration,
                    self.slot.registry.socket_ref.clone(),
                    SelectNotification::Abort(reason.clone()),
                );
            }
        }
        for (_, registration) in pending {
            cancel_select_registration(&registration);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.retained {
            self.release();
        }
    }
}

#[derive(Clone, Copy)]
enum ReceiveKind {
    From,
    Binary,
    Message,
    Batch,
}

enum ResultFacts {
    Batch {
        messages: Vec<crate::raw_sockopt::ReceivedBatchMessage>,
        select_read: bool,
    },
    Data {
        bytes: Vec<u8>,
        address: crate::raw_sockopt::ReceivedAddress,
        select_read: bool,
        kind: ReceiveKind,
        message: Option<crate::raw_sockopt::ReceivedMessage>,
    },
    Error(&'static str),
    Select,
    Timeout,
}

struct ResultSeed {
    reservation: Reservation,
    result: ResultFacts,
}
impl YieldingBifSeed for ResultSeed {
    fn root_seed_count(&self) -> usize {
        0
    }
    fn root_seed(&self, _: usize) -> Option<YieldingRootSeed> {
        None
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        Ok(self)
    }
}

fn binary<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    copy.extend_from_slice(bytes);
    builder.binary(OwnedBinaryBytes::from_vec(copy))
}

fn address<'build>(
    builder: &mut TermBuilder<'build>,
    address: &crate::raw_sockopt::ReceivedAddress,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let bytes = &address.bytes;
    let data_offset = std::mem::offset_of!(libc::sockaddr, sa_data);
    if address.reported_len > std::mem::size_of::<libc::sockaddr_storage>() {
        return builder.atom(Atom::known("bad_data"));
    }
    if address.reported_len > 0 && address.reported_len < data_offset {
        return binary(builder, bytes);
    }
    if address.family == libc::AF_INET && bytes.len() >= std::mem::size_of::<libc::sockaddr_in>() {
        let ip_offset = std::mem::offset_of!(libc::sockaddr_in, sin_addr);
        let ip = &bytes[ip_offset..ip_offset + 4];
        let parts = [
            builder.small(i64::from(ip[0]))?,
            builder.small(i64::from(ip[1]))?,
            builder.small(i64::from(ip[2]))?,
            builder.small(i64::from(ip[3]))?,
        ];
        let ip = builder.tuple(&parts)?;
        let port_offset = std::mem::offset_of!(libc::sockaddr_in, sin_port);
        let port = builder.small(i64::from(u16::from_be_bytes(
            bytes[port_offset..port_offset + 2]
                .try_into()
                .expect("bounded port"),
        )))?;
        let family = builder.atom(Atom::known("inet"))?;
        return builder.ordered_atom_map(&[
            (Atom::known("addr"), ip),
            (Atom::known("family"), family),
            (Atom::known("port"), port),
        ]);
    }
    if address.family == libc::AF_INET6 && bytes.len() >= std::mem::size_of::<libc::sockaddr_in6>()
    {
        let ip_offset = std::mem::offset_of!(libc::sockaddr_in6, sin6_addr);
        let ip_bytes = &bytes[ip_offset..ip_offset + 16];
        let parts = [
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[0], ip_bytes[1]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[2], ip_bytes[3]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[4], ip_bytes[5]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[6], ip_bytes[7]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[8], ip_bytes[9]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[10], ip_bytes[11]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[12], ip_bytes[13]])))?,
            builder.small(i64::from(u16::from_be_bytes([ip_bytes[14], ip_bytes[15]])))?,
        ];
        let ip = builder.tuple(&parts)?;
        let port_offset = std::mem::offset_of!(libc::sockaddr_in6, sin6_port);
        let port = builder.small(i64::from(u16::from_be_bytes(
            bytes[port_offset..port_offset + 2]
                .try_into()
                .expect("bounded port"),
        )))?;
        let flow_offset = std::mem::offset_of!(libc::sockaddr_in6, sin6_flowinfo);
        let flow = builder.small(i64::from(u32::from_be_bytes(
            bytes[flow_offset..flow_offset + 4]
                .try_into()
                .expect("bounded flow"),
        )))?;
        let scope_offset = std::mem::offset_of!(libc::sockaddr_in6, sin6_scope_id);
        let scope = builder.small(i64::from(u32::from_ne_bytes(
            bytes[scope_offset..scope_offset + 4]
                .try_into()
                .expect("bounded scope"),
        )))?;
        let family = builder.atom(Atom::known("inet6"))?;
        return builder.ordered_atom_map(&[
            (Atom::known("addr"), ip),
            (Atom::known("family"), family),
            (Atom::known("flowinfo"), flow),
            (Atom::known("port"), port),
            (Atom::known("scope_id"), scope),
        ]);
    }
    if address.family == libc::AF_UNIX
        && bytes.len() >= std::mem::offset_of!(libc::sockaddr_un, sun_path)
    {
        let path = &bytes[std::mem::offset_of!(libc::sockaddr_un, sun_path)..];
        let length = if cfg!(target_os = "linux") && path.first() == Some(&0) {
            path.len()
        } else {
            path.iter()
                .position(|byte| *byte == 0)
                .unwrap_or(path.len())
        };
        let path = binary(builder, &path[..length])?;
        let family = builder.atom(Atom::known("local"))?;
        return builder
            .ordered_atom_map(&[(Atom::known("family"), family), (Atom::known("path"), path)]);
    }
    let family = match address.family {
        libc::AF_UNSPEC => builder.atom(Atom::known("unspec"))?,
        libc::AF_INET => builder.atom(Atom::known("inet"))?,
        libc::AF_INET6 => builder.atom(Atom::known("inet6"))?,
        libc::AF_UNIX => builder.atom(Atom::known("local"))?,
        other => builder.small(i64::from(other))?,
    };
    let suffix = binary(builder, bytes.get(data_offset..).unwrap_or(&[]))?;
    builder.ordered_atom_map(&[
        (Atom::known("addr"), suffix),
        (Atom::known("family"), family),
    ])
}

fn message_term<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
    source: &crate::raw_sockopt::ReceivedAddress,
    message: &crate::raw_sockopt::ReceivedMessage,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let bytes = binary(builder, bytes)?;
    let nil = builder.nil()?;
    let iov = builder.cons(bytes, nil)?;
    let control = controls(builder, &message.control)?;
    let flags = message_flags(builder, message.flags)?;
    if source.reported_len != 0 {
        let source = address(builder, source)?;
        builder.ordered_atom_map(&[
            (Atom::known("addr"), source),
            (Atom::known("ctrl"), control),
            (Atom::known("flags"), flags),
            (Atom::known("iov"), iov),
        ])
    } else {
        builder.ordered_atom_map(&[
            (Atom::known("ctrl"), control),
            (Atom::known("flags"), flags),
            (Atom::known("iov"), iov),
        ])
    }
}

impl YieldingBifContinuation for ResultSeed {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], |builder, _| {
            let result = match &self.result {
                ResultFacts::Batch {
                    messages,
                    select_read,
                } => {
                    let mut list = builder.nil()?;
                    for value in messages.iter().rev() {
                        let value = message_term(
                            builder,
                            &value.bytes,
                            &value.message.address,
                            &value.message,
                        )?;
                        list = builder.cons(value, list)?;
                    }
                    let tag = builder.atom(Atom::known(if *select_read {
                        "select_read"
                    } else {
                        "ok"
                    }))?;
                    builder.tuple(&[tag, list])?
                }
                ResultFacts::Data {
                    bytes,
                    address: source,
                    select_read,
                    kind,
                    message,
                } => {
                    let bytes = binary(builder, bytes)?;
                    let pair = match kind {
                        ReceiveKind::From => {
                            let source = address(builder, source)?;
                            builder.tuple(&[source, bytes])?
                        }
                        ReceiveKind::Binary => bytes,
                        ReceiveKind::Batch => {
                            unreachable!("batch owns its original message vector")
                        }
                        ReceiveKind::Message => {
                            let message = message.as_ref().expect("message receive facts");
                            let nil = builder.nil()?;
                            let iov = builder.cons(bytes, nil)?;
                            let control = controls(builder, &message.control)?;
                            let flags = message_flags(builder, message.flags)?;
                            if source.reported_len != 0 {
                                let source = address(builder, source)?;
                                builder.ordered_atom_map(&[
                                    (Atom::known("addr"), source),
                                    (Atom::known("ctrl"), control),
                                    (Atom::known("flags"), flags),
                                    (Atom::known("iov"), iov),
                                ])?
                            } else {
                                builder.ordered_atom_map(&[
                                    (Atom::known("ctrl"), control),
                                    (Atom::known("flags"), flags),
                                    (Atom::known("iov"), iov),
                                ])?
                            }
                        }
                    };
                    let tag = builder.atom(Atom::known(if *select_read {
                        "select_read"
                    } else {
                        "ok"
                    }))?;
                    builder.tuple(&[tag, pair])?
                }
                ResultFacts::Error(reason) => {
                    let error = builder.atom(Atom::known("error"))?;
                    let reason = builder.atom(Atom::known(reason))?;
                    builder.tuple(&[error, reason])?
                }
                ResultFacts::Select => builder.atom(Atom::known("select"))?,
                ResultFacts::Timeout => builder.atom(Atom::known("timeout"))?,
            };
            builder.select_result(result)
        })?;
        if let ResultFacts::Data {
            message: Some(message),
            ..
        } = &mut self.result
        {
            use std::os::fd::IntoRawFd;
            for owner in message.rights.drain(..) {
                let _ = owner.into_raw_fd();
            }
        }
        if let ResultFacts::Batch { messages, .. } = &mut self.result {
            use std::os::fd::IntoRawFd;
            for value in messages {
                for owner in value.message.rights.drain(..) {
                    let _ = owner.into_raw_fd();
                }
            }
        }
        match self.result {
            ResultFacts::Select
            | ResultFacts::Batch {
                select_read: true, ..
            }
            | ResultFacts::Data {
                select_read: true, ..
            } => {
                if let Some(registration) = &self.reservation.registration {
                    self.reservation.retained = true;
                    self.reservation
                        .slot
                        .read_selected
                        .store(true, Ordering::Release);
                    arm_selected_recv_ready(&self.reservation.slot, Arc::clone(registration));
                }
            }
            ResultFacts::Error(reason) => self.reservation.abort(reason),
            _ => self.reservation.release(),
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

/// Receive one source-address/payload pair without replaying consumed input.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_recvfrom",
    arity = 4,
    cost = 20,
    visibility = "private_nif"
)]
pub fn receive<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    receive_kind(call, args, ReceiveKind::From)
}

pub(super) fn receive_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    receive_kind(call, args, ReceiveKind::Binary)
}

/// Receive a message, its source address, ancillary data, and host flags.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_recvmsg",
    arity = 5,
    cost = 20,
    visibility = "private_nif"
)]
pub fn receive_message<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    receive_kind(call, args, ReceiveKind::Message)
}

/// Receive one kernel message vector through the original selected read FIFO.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_recvmmsg",
    arity = 6,
    cost = 20,
    visibility = "private_nif"
)]
pub fn receive_messages<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    receive_kind(call, args, ReceiveKind::Batch)
}

fn receive_kind<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: ReceiveKind,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(error) => return selected_socket_raise(call, error),
    };
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_recv_handle_arg_at(
        args,
        &registry,
        if matches!(kind, ReceiveKind::Batch) {
            5
        } else if matches!(kind, ReceiveKind::Message) {
            4
        } else {
            3
        },
    ) {
        Ok(handle) => handle,
        Err(error) => return selected_socket_raise(call, error),
    };
    let batch_count = if matches!(kind, ReceiveKind::Batch) {
        // OTP checks every scalar's integer class before selecting a range error.
        for ordinal in 1..=4 {
            match args.with_term_ref(ordinal, |term| term.integer_sign_magnitude()) {
                Ok(Ok(
                    RegionSetIntegerSignMagnitude::Nonnegative(_)
                    | RegionSetIntegerSignMagnitude::Negative(_)
                    | RegionSetIntegerSignMagnitude::PositiveOverflow
                    | RegionSetIntegerSignMagnitude::NegativeOverflow,
                )) => {}
                Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
                Ok(Err(RegionSetTermProjectionRejection::Allocation))
                | Err(BifArgAccessRejection::Projection(
                    RegionSetTermProjectionRejection::Allocation,
                )) => return selected_socket_raise(call, ExceptionSpec::SystemLimit),
                _ => return selected_socket_raise(call, ExceptionSpec::RustPanic),
            }
        }
        let count = match receive_size(args, 1) {
            Ok(value) if value != 0 && u32::try_from(value).is_ok() => value.min(1024),
            Ok(_) | Err(SizeFailure::Range) => return selected_socket_integer_range(call, args, 1),
            Err(SizeFailure::Exception(error)) => return selected_socket_raise(call, error),
        };
        Some(count)
    } else {
        None
    };
    let offset = usize::from(batch_count.is_some());
    let (length, control_size, flags) = if !matches!(kind, ReceiveKind::From) {
        let length = match receive_size(args, 1 + offset) {
            Ok(value) => value,
            Err(SizeFailure::Range) => {
                return selected_socket_integer_range(call, args, 1 + offset);
            }
            Err(SizeFailure::Exception(error)) => return selected_socket_raise(call, error),
        };
        let control = if matches!(kind, ReceiveKind::Message | ReceiveKind::Batch) {
            match receive_size(args, 2 + offset) {
                Ok(value) => value,
                Err(SizeFailure::Range) => {
                    return selected_socket_integer_range(call, args, 2 + offset);
                }
                Err(SizeFailure::Exception(error)) => return selected_socket_raise(call, error),
            }
        } else {
            0
        };
        let flags_ordinal = if matches!(kind, ReceiveKind::Message | ReceiveKind::Batch) {
            3 + offset
        } else {
            2
        };
        let flags = match selected_socket_option_number(args, flags_ordinal) {
            Ok(Some(value)) => value,
            Ok(None) => return selected_socket_integer_range(call, args, flags_ordinal),
            Err(error) => return selected_socket_raise(call, error),
        };
        (length, control, flags)
    } else {
        // Classify flags before selecting either integer-range envelope: OTP
        // reports badarg when either scalar is noninteger, even if the other
        // integer is outside its host width. Range refusal is deferred below.
        let flags = match selected_socket_option_number(args, 2) {
            Ok(flags) => flags,
            Err(error) => return selected_socket_raise(call, error),
        };
        let length = match args.with_term_ref(1, |term| term.integer_sign_magnitude()) {
            Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
                match isize::try_from(value) {
                    Ok(value) => value as usize,
                    Err(_) => return selected_socket_integer_range(call, args, 1),
                }
            }
            Ok(Ok(
                RegionSetIntegerSignMagnitude::Negative(_)
                | RegionSetIntegerSignMagnitude::PositiveOverflow
                | RegionSetIntegerSignMagnitude::NegativeOverflow,
            )) => return selected_socket_integer_range(call, args, 1),
            Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
            Ok(Err(RegionSetTermProjectionRejection::Allocation))
            | Err(BifArgAccessRejection::Projection(
                RegionSetTermProjectionRejection::Allocation,
            )) => {
                return selected_socket_raise(call, ExceptionSpec::SystemLimit);
            }
            _ => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        let Some(flags) = flags else {
            return selected_socket_integer_range(call, args, 2);
        };
        (length, 0, flags)
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    if slot
        .accept_queue
        .lock()
        .expect("accept queue poisoned")
        .current
        .is_some()
    {
        return selected_sendto_invalid_error(call, args, "state");
    }
    let poll = matches!(&handle, SelectedRecvHandle::Poll);
    let owner = async_bif::owning_pid_attribution();
    let mut reservation = Reservation {
        slot: Arc::clone(&slot),
        registration: None,
        key: None,
        retained: false,
    };
    {
        let queue = slot.read_queue.lock().expect("read queue poisoned");
        let pending = slot.pending_recv.lock().expect("pending receive poisoned");
        if poll
            && let Some(key) = queue.current
            && let Some(registration) = pending.get(&key)
            && Some(&registration.owner) == owner.as_ref()
        {
            // A poll by the current reader finishes that earlier selected
            // position, while keeping poll's timeout and non-select envelope.
            reservation.key = Some(key);
            reservation.registration = Some(Arc::clone(registration));
        }
        let another = queue
            .current
            .and_then(|key| pending.get(&key))
            .is_some_and(|registration| Some(&registration.owner) != owner.as_ref());
        if another {
            if pending
                .values()
                .any(|registration| Some(&registration.owner) == owner.as_ref())
            {
                return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
            }
            if matches!(&handle, SelectedRecvHandle::Poll) {
                return call
                    .return_atom(args, Atom::known("timeout"))
                    .unwrap_or_else(|error| {
                        selected_socket_raise(call, selected_socket_install_failure(error))
                    });
            }
        }
    }
    if let SelectedRecvHandle::Select { reference, key } = handle {
        let Some(owner) = owner else {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        };
        if owner.local_parts(&registry.identity_domain).is_none()
            || tokio::runtime::Handle::try_current().is_err()
        {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        }
        reservation.key = Some(key);
        match admit_operation_ref(&slot.read_queue, &slot.pending_recv, key, reference, owner) {
            QueueAdmission::Active(registration) => reservation.registration = Some(registration),
            QueueAdmission::Waiting(registration) => {
                let outcome = call.return_atom(args, Atom::known("select"));
                match outcome {
                    Ok(outcome) => {
                        slot.read_selected.store(true, Ordering::Release);
                        drop(state);
                        arm_selected_recv_ready(&slot, registration);
                        return outcome;
                    }
                    Err(error) => {
                        if let Some(registration) = take_owned_queued_select(
                            &slot.read_queue,
                            &slot.pending_recv,
                            &key,
                            async_bif::owning_pid_attribution().as_ref(),
                        ) {
                            cancel_select_registration(&registration);
                        }
                        return selected_socket_raise(call, selected_socket_install_failure(error));
                    }
                }
            }
            QueueAdmission::SystemLimit => {
                return selected_open_result(call, args, "error", "system_limit");
            }
        }
    }
    let (size, control_size, select_read) = {
        let otp = slot.otp.lock().expect("socket options poisoned");
        (
            if length == 0 { otp.rbufsz } else { length },
            if control_size == 0 {
                otp.rctrlsz
            } else {
                control_size
            },
            otp.select_read && !poll,
        )
    };
    let mut bytes = Vec::new();
    if batch_count.is_none() {
        if bytes.try_reserve_exact(size).is_err() {
            return selected_open_result(call, args, "error", "system_limit");
        }
        bytes.resize(size, 0);
    }
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    let mut read_once = |fd| {
        if let Some(count) = batch_count {
            crate::raw_sockopt::recvmmsg_ordinal(fd, count, size, control_size, flags)
                .map(|messages| (0, None, None, Some(messages)))
        } else if matches!(kind, ReceiveKind::Message) {
            crate::raw_sockopt::recvmsg_ordinal(fd, &mut bytes, control_size, flags)
                .map(|message| (message.count, None, Some(message), None))
        } else {
            crate::raw_sockopt::recvfrom_ordinal(fd, &mut bytes, flags)
                .map(|(count, address)| (count, Some(address), None, None))
        }
    };
    let received = match &*state {
        SockState::Stream(stream) => match stream.rd.try_lock() {
            Ok(read) => {
                use std::os::fd::AsRawFd;
                read_once(read.as_fd().as_raw_fd())
            }
            Err(_) => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        },
        _ => read_once(slot.primary_fd),
    };
    let result = match received {
        Ok((_, _, _, Some(messages))) => {
            let mut counters = slot.counters.lock().expect("socket counters poisoned");
            for value in &messages {
                counters.read_success(value.message.count);
            }
            let select_read = select_read && !messages.is_empty();
            ResultFacts::Batch {
                messages,
                select_read,
            }
        }
        Ok((0, _, _, None)) if matches!(slot.typ, SockType::Stream) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            ResultFacts::Error("closed")
        }
        Ok((count, address, mut message, None)) => {
            let address = match address {
                Some(address) => address,
                None => {
                    let message = message.as_mut().expect("message address facts");
                    crate::raw_sockopt::ReceivedAddress {
                        family: message.address.family,
                        reported_len: message.address.reported_len,
                        bytes: std::mem::take(&mut message.address.bytes),
                    }
                }
            };
            bytes.truncate(count.min(bytes.len()));
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(bytes.len());
            ResultFacts::Data {
                bytes,
                address,
                select_read,
                kind,
                message,
            }
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            if !poll {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                ResultFacts::Select
            } else {
                ResultFacts::Timeout
            }
        }
        Err(error) if error.kind() == io::ErrorKind::OutOfMemory => {
            ResultFacts::Error("system_limit")
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            ResultFacts::Error(io_reason(&error))
        }
    };
    drop(state);
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ResultSeed {
        reservation,
        result,
    }))
}

enum SizeFailure {
    Range,
    Exception(ExceptionSpec),
}
fn receive_size(args: BifArgs<'_>, ordinal: usize) -> Result<usize, SizeFailure> {
    match args.with_term_ref(ordinal, |term| term.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => isize::try_from(value)
            .map(|value| value as usize)
            .map_err(|_| SizeFailure::Range),
        Ok(Ok(
            RegionSetIntegerSignMagnitude::Negative(_)
            | RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => Err(SizeFailure::Range),
        Ok(Ok(_)) => Err(SizeFailure::Exception(ExceptionSpec::Badarg)),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(SizeFailure::Exception(ExceptionSpec::SystemLimit))
        }
        _ => Err(SizeFailure::Exception(ExceptionSpec::RustPanic)),
    }
}

fn message_flags<'build>(
    builder: &mut TermBuilder<'build>,
    mut flags: i32,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(13)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let masks = [
        #[cfg(any(target_os = "linux", target_os = "android"))]
        (libc::MSG_CMSG_CLOEXEC, "cmsg_cloexec"),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        (libc::MSG_CONFIRM, "confirm"),
        (libc::MSG_CTRUNC, "ctrunc"),
        (libc::MSG_DONTROUTE, "dontroute"),
        (libc::MSG_EOR, "eor"),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        (libc::MSG_ERRQUEUE, "errqueue"),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        (libc::MSG_MORE, "more"),
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        (libc::MSG_NOSIGNAL, "nosignal"),
        (libc::MSG_OOB, "oob"),
        (libc::MSG_PEEK, "peek"),
        (libc::MSG_TRUNC, "trunc"),
    ];
    for (mask, name) in masks {
        if mask != 0 && flags & mask == mask {
            flags &= !mask;
            values.push(builder.atom(Atom::known(name))?);
        }
    }
    if flags != 0 {
        values.push(builder.small(i64::from(flags))?);
    }
    let mut list = builder.nil()?;
    for value in values.into_iter().rev() {
        list = builder.cons(value, list)?;
    }
    Ok(list)
}

fn controls<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut values = Vec::new();
    let mut offset = 0usize;
    while let Some(header) = crate::raw_sockopt::received_control_header(bytes, offset) {
        let header = match header {
            Ok(header) => header,
            Err(()) => {
                values
                    .try_reserve(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                values.push(builder.atom(Atom::known("bad_data"))?);
                break;
            }
        };
        let level = header.level;
        let kind = header.kind;
        let data = &bytes[header.data];
        let level_value = match level {
            libc::SOL_SOCKET => builder.atom(Atom::known("socket"))?,
            libc::IPPROTO_IP => builder.atom(Atom::known("ip"))?,
            libc::IPPROTO_IPV6 => builder.atom(Atom::known("ipv6"))?,
            other => builder.small(i64::from(other))?,
        };
        #[cfg(target_os = "linux")]
        let name = selected_pktoption_name(level, kind);
        #[cfg(not(target_os = "linux"))]
        let name: Option<&str> = None;
        let kind_value = match name {
            Some(name) => builder.atom(Atom::known(name))?,
            None => builder.small(i64::from(kind))?,
        };
        #[cfg(target_os = "linux")]
        let value = selected_pktoption_value(builder, level, name, data)?;
        #[cfg(not(target_os = "linux"))]
        let value: Option<BuiltTerm<'build>> = None;
        let data = binary(builder, data)?;
        let message = if let Some(value) = value {
            builder.ordered_atom_map(&[
                (Atom::known("data"), data),
                (Atom::known("level"), level_value),
                (Atom::known("type"), kind_value),
                (Atom::known("value"), value),
            ])?
        } else {
            builder.ordered_atom_map(&[
                (Atom::known("data"), data),
                (Atom::known("level"), level_value),
                (Atom::known("type"), kind_value),
            ])?
        };
        values
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        values.push(message);
        offset = header.next;
    }
    let mut list = builder.nil()?;
    for value in values.into_iter().rev() {
        list = builder.cons(value, list)?;
    }
    Ok(list)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use dreamvm_error::*;
    use dreamvm_term::{
        OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, PreparedTermBuildPlan,
        SchedulerTermLease, VmIdentityRuntimeOwner,
    };
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixDatagram;

    // This destination injects only an atomic publication refusal. Accepted
    // plans use the real ProcessHeap graph builder and exact VM term lease.
    struct Destination<'lease> {
        lease: &'lease SchedulerTermLease,
        reject: bool,
        result: Option<OwnedTerm>,
        accepted: usize,
    }
    impl YieldingResumeDestination for Destination<'_> {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_term_plan(
            &mut self,
            plan: PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(roots.is_empty());
            assert!(matches!(target, YieldingBuildTarget::Return));
            if self.reject {
                return Err(YieldingResumeFailure::RootInventory);
            }
            let (value, incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(self.lease, plan, |atom| {
                    Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                        &atom,
                    ))
                })
                .unwrap_or_else(|_| panic!("received message graph build failed"));
            assert!(!incident);
            assert!(self.result.replace(value).is_none());
            self.accepted += 1;
            Ok(())
        }
    }

    #[derive(Default)]
    struct Binaries(Vec<Vec<u8>>);
    impl OwnedTermVisitor for Binaries {
        type Error = std::convert::Infallible;
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            if let OwnedTermVisitEvent::Binary { bytes, tail_bits } = event {
                assert_eq!(tail_bits, 0);
                self.0.push(bytes);
            }
            Ok(())
        }
    }

    #[test]
    fn received_rights_survive_result_refusal_and_transfer_or_close_on_terminal() {
        for cancel in [true, false] {
            let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
            let runtime = VmIdentityRuntimeOwner::new(registry.identity_domain.clone());
            let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
            let (sender, receiver) = UnixDatagram::pair().unwrap();
            let (source, peer) = UnixDatagram::pair().unwrap();
            let original_fd = source.as_raw_fd();
            let identity = std::fs::read_link(format!("/proc/self/fd/{original_fd}")).unwrap();
            let control = crate::raw_sockopt::sendmsg_control(
                &[crate::raw_sockopt::SendControl {
                    level: libc::SOL_SOCKET,
                    kind: libc::SCM_RIGHTS,
                    data: original_fd.to_ne_bytes().to_vec(),
                }],
                128,
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                crate::raw_sockopt::sendmsg_ordinal(
                    sender.as_raw_fd(),
                    &[b"received".to_vec()],
                    0,
                    None,
                    &control
                )
                .unwrap(),
                8
            );
            let mut bytes = vec![0; 16];
            let mut message = crate::raw_sockopt::recvmsg_ordinal(
                receiver.as_raw_fd(),
                &mut bytes,
                128,
                libc::MSG_CMSG_CLOEXEC,
            )
            .unwrap();
            assert_eq!(message.count, 8);
            assert_eq!(message.rights.len(), 1);
            let received_fd = message.rights[0].as_raw_fd();
            assert_ne!(received_fd, original_fd);
            assert_eq!(
                std::fs::read_link(format!("/proc/self/fd/{received_fd}")).unwrap(),
                identity
            );
            bytes.truncate(message.count);
            let address = crate::raw_sockopt::ReceivedAddress {
                family: message.address.family,
                reported_len: message.address.reported_len,
                bytes: std::mem::take(&mut message.address.bytes),
            };
            let slot = Arc::new(Slot::new(
                SocketRegistryEntry {
                    socket_ref: registry.identity_domain.mint_ref([910, 0, 0]).unwrap(),
                    registry_inbox: Arc::new(NativeMessageInbox::new()),
                    use_registry: std::sync::atomic::AtomicBool::new(false),
                },
                SockDomain::Local,
                SockType::Dgram,
                0,
                None,
                SockState::Raw(receiver.into()),
            ));
            let key = [911, 0, 0];
            let reference = registry.identity_domain.mint_ref(key).unwrap();
            let pid = registry.identity_domain.mint_pid(83, 0).unwrap();
            let registration = match admit_operation_ref(
                &slot.read_queue,
                &slot.pending_recv,
                key,
                reference,
                pid,
            ) {
                QueueAdmission::Active(registration) => registration,
                _ => panic!("first reader was not admitted"),
            };
            let mut seed = ResultSeed {
                reservation: Reservation {
                    slot: Arc::clone(&slot),
                    registration: Some(registration),
                    key: Some(key),
                    retained: false,
                },
                result: ResultFacts::Data {
                    bytes,
                    address,
                    select_read: false,
                    kind: ReceiveKind::Message,
                    message: Some(message),
                },
            };
            let mut destination = Destination {
                lease: &lease,
                reject: true,
                result: None,
                accepted: 0,
            };
            assert!(matches!(
                seed.resume(&mut YieldingResumeContext::new(&mut destination)),
                Err(YieldingResumeFailure::RootInventory)
            ));
            assert!(destination.result.is_none());
            assert_eq!(slot.read_queue.lock().unwrap().current, Some(key));
            assert!(slot.pending_recv.lock().unwrap().contains_key(&key));
            assert_eq!(
                std::fs::read_link(format!("/proc/self/fd/{received_fd}")).unwrap(),
                identity
            );
            nix::sys::socket::send(received_fd, b"live", nix::sys::socket::MsgFlags::empty())
                .unwrap();
            let mut proof = [0; 4];
            assert_eq!(peer.recv(&mut proof).unwrap(), 4);
            assert_eq!(&proof, b"live");
            if cancel {
                drop(seed);
                assert_ne!(
                    std::fs::read_link(format!("/proc/self/fd/{received_fd}")).ok(),
                    Some(identity.clone())
                );
                assert_eq!(destination.accepted, 0);
            } else {
                destination.reject = false;
                assert!(matches!(
                    seed.resume(&mut YieldingResumeContext::new(&mut destination)),
                    Ok(YieldingBifStep::Complete { .. })
                ));
                assert_eq!(destination.accepted, 1);
                let ResultFacts::Data {
                    message: Some(message),
                    ..
                } = &seed.result
                else {
                    panic!("received message facts disappeared");
                };
                assert!(message.rights.is_empty());
                drop(seed);
                assert_eq!(
                    std::fs::read_link(format!("/proc/self/fd/{received_fd}")).unwrap(),
                    identity
                );
                let mut binaries = Binaries::default();
                assert!(
                    destination
                        .result
                        .take()
                        .unwrap()
                        .visit_consuming(&mut binaries)
                        .is_ok()
                );
                assert!(binaries.0.contains(&received_fd.to_ne_bytes().to_vec()));
                assert!(binaries.0.contains(&b"received".to_vec()));
                nix::sys::socket::send(received_fd, b"live", nix::sys::socket::MsgFlags::empty())
                    .unwrap();
                assert_eq!(peer.recv(&mut proof).unwrap(), 4);
                nix::unistd::close(received_fd).unwrap();
                assert_ne!(
                    std::fs::read_link(format!("/proc/self/fd/{received_fd}")).ok(),
                    Some(identity.clone())
                );
            }
            assert!(slot.read_queue.lock().unwrap().current.is_none());
            assert!(slot.pending_recv.lock().unwrap().is_empty());
            assert_eq!(
                std::fs::read_link(format!("/proc/self/fd/{original_fd}")).unwrap(),
                identity
            );
        }
    }
}
