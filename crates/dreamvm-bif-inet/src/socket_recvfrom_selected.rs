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

enum ResultFacts {
    Data {
        bytes: Vec<u8>,
        address: crate::raw_sockopt::ReceivedAddress,
        select_read: bool,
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
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(8)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for pair in bytes[ip_offset..ip_offset + 16].chunks_exact(2) {
            parts.push(builder.small(i64::from(u16::from_be_bytes([pair[0], pair[1]])))?);
        }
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

impl YieldingBifContinuation for ResultSeed {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], |builder, _| {
            let result = match &self.result {
                ResultFacts::Data {
                    bytes,
                    address: source,
                    select_read,
                } => {
                    let source = address(builder, source)?;
                    let bytes = binary(builder, bytes)?;
                    let pair = builder.tuple(&[source, bytes])?;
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
        match self.result {
            ResultFacts::Select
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
    let handle = match selected_recv_handle_arg(args, &registry) {
        Ok(handle) => handle,
        Err(error) => return selected_socket_raise(call, error),
    };
    // Classify flags before selecting either integer-range envelope: OTP
    // reports badarg when either scalar is noninteger, even if the other
    // integer is outside its host width. Range refusal is deferred below.
    let flags = match selected_socket_option_number(args, 2) {
        Ok(flags) => flags,
        Err(error) => return selected_socket_raise(call, error),
    };
    let length = match args.with_term_ref(1, |term| term.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => match isize::try_from(value) {
            Ok(value) => value as usize,
            Err(_) => return selected_socket_integer_range(call, args, 1),
        },
        Ok(Ok(
            TermIntegerSignMagnitude::Negative(_)
            | TermIntegerSignMagnitude::PositiveOverflow
            | TermIntegerSignMagnitude::NegativeOverflow,
        )) => return selected_socket_integer_range(call, args, 1),
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        _ => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(flags) = flags else {
        return selected_socket_integer_range(call, args, 2);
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
    let (size, select_read) = {
        let otp = slot.otp.lock().expect("socket options poisoned");
        (
            if length == 0 { otp.rbufsz } else { length },
            otp.select_read && !poll,
        )
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return selected_open_result(call, args, "error", "system_limit");
    }
    bytes.resize(size, 0);
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    let received = match &*state {
        SockState::Stream(stream) => match stream.rd.try_lock() {
            Ok(read) => {
                use std::os::fd::AsRawFd;
                crate::raw_sockopt::recvfrom_ordinal(read.as_fd().as_raw_fd(), &mut bytes, flags)
            }
            Err(_) => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        },
        _ => crate::raw_sockopt::recvfrom_ordinal(slot.primary_fd, &mut bytes, flags),
    };
    let result = match received {
        Ok((0, _)) if matches!(slot.typ, SockType::Stream) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            ResultFacts::Error("closed")
        }
        Ok((count, address)) => {
            bytes.truncate(count.min(bytes.len()));
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(bytes.len());
            ResultFacts::Data {
                bytes,
                address,
                select_read,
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
