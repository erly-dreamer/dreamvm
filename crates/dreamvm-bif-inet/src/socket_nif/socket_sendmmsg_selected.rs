//! Selected `prim_socket:nif_sendmmsg/4` over the retained message-list root.

use super::*;

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
#[cfg(target_os = "linux")]
use dreamvm_term::PreparedTermBuildPlan;

/// Submit a bounded batch after validating the complete outer message list.
/// The OTP wrapper owns the original maps and unsent suffix across select.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendmmsg",
    arity = 4,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendmmsg_4_selected<'call>(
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
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_select_handle_arg(args, 3) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let list = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell)) => {
            true
        }
        Ok(Ok(_)) => false,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    if !list {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (slot, handle_key, flags);
        return dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(
            UnsupportedMmsgSeed,
        ));
    }

    #[cfg(target_os = "linux")]
    {
        let Some(slot) = slot else {
            return selected_open_result(call, args, "error", "closed");
        };
        {
            let state = slot.state.lock().expect("socket slot poisoned");
            match &*state {
                SockState::Closed => return selected_open_result(call, args, "error", "closed"),
                SockState::Connecting(_)
                | SockState::Nonowning {
                    connecting: true, ..
                } => return selected_sendto_invalid_error(call, args, "state"),
                _ => {}
            }
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        }
        let Some(owner) = async_bif::owning_pid_attribution() else {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        };
        if owner.local_parts(&registry.identity_domain).is_none() {
            return selected_socket_raise(call, ExceptionSpec::NoRuntime);
        }
        {
            let queue = slot.write_queue.lock().expect("write queue poisoned");
            let pending = slot.pending_send.lock().expect("pending send poisoned");
            if queue.current.is_some_and(|current| {
                pending
                    .get(&current)
                    .is_some_and(|registration| registration.owner != owner)
            }) && queue.waiting.iter().any(|key| {
                pending
                    .get(key)
                    .is_some_and(|registration| registration.owner == owner)
            }) {
                return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
            }
        }
        let already_current = slot
            .write_queue
            .lock()
            .expect("write queue poisoned")
            .current
            .is_some();
        let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
            QueueAdmission::Waiting(registration) => {
                let outcome = match call.return_atom(args, Atom::known("select")) {
                    Ok(outcome) => outcome,
                    Err(failure) => {
                        if let Some(registration) = take_owned_queued_select(
                            &slot.write_queue,
                            &slot.pending_send,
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
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
                return outcome;
            }
            QueueAdmission::SystemLimit => {
                return selected_open_result(call, args, "error", "system_limit");
            }
            QueueAdmission::Active(registration) => registration,
        };
        let writer = MmsgWriter {
            slot,
            owner,
            registration,
            release_on_drop: !already_current,
            already_current,
        };
        dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(MmsgSeed {
            writer,
            flags,
        }))
    }
}

#[cfg(not(target_os = "linux"))]
struct UnsupportedMmsgSeed;

#[cfg(not(target_os = "linux"))]
impl YieldingBifSeed for UnsupportedMmsgSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [cursor] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(UnsupportedMmsgContinuation { cursor: *cursor }))
    }
}

#[cfg(not(target_os = "linux"))]
struct UnsupportedMmsgContinuation {
    cursor: YieldingRootId,
}

#[cfg(not(target_os = "linux"))]
impl YieldingBifContinuation for UnsupportedMmsgContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        while work < 64 {
            match context.pop_list_root(self.cursor) {
                Ok(YieldingListCell::Cons { head }) => {
                    context.release_root(head)?;
                    work += 1;
                }
                Ok(YieldingListCell::Nil) => {
                    let terminal = context.raise_error(&[], |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let reason = builder.atom(Atom::known("notsup"))?;
                        builder.select_result(reason)
                    });
                    return match terminal {
                        Ok(()) => Ok(YieldingBifStep::Complete {
                            reductions: work.max(1),
                        }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => Ok(YieldingBifStep::Yielded { reductions: work }),
                        Err(error) => Err(error),
                    };
                }
                Ok(YieldingListCell::Improper) => {
                    return match context.raise_badarg() {
                        Ok(()) => Ok(YieldingBifStep::Complete {
                            reductions: work.max(1),
                        }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => Ok(YieldingBifStep::Yielded { reductions: work }),
                        Err(error) => Err(error),
                    };
                }
                Err(YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory) => {
                    return Ok(YieldingBifStep::Yielded { reductions: work });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(YieldingBifStep::Yielded { reductions: work })
    }
}

#[cfg(target_os = "linux")]
struct MmsgWriter {
    slot: Arc<Slot>,
    owner: Pid,
    registration: Arc<SelectRegistration>,
    release_on_drop: bool,
    already_current: bool,
}

#[cfg(target_os = "linux")]
impl MmsgWriter {
    fn finish(&mut self) {
        complete_operation(
            &self.slot.write_queue,
            &self.slot.pending_send,
            Some(&self.owner),
        );
        self.release_on_drop = false;
    }

    fn arm(&mut self) {
        self.slot.write_selected.store(true, Ordering::Release);
        arm_queued_sendto_ready_ref(&self.slot, Arc::clone(&self.registration));
        self.release_on_drop = false;
    }
}

#[cfg(target_os = "linux")]
impl Drop for MmsgWriter {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.finish();
        }
    }
}

#[cfg(target_os = "linux")]
struct MmsgSeed {
    writer: MmsgWriter,
    flags: i32,
}

#[cfg(target_os = "linux")]
impl YieldingBifSeed for MmsgSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [validation, projection] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(MmsgContinuation {
            writer: self.writer,
            flags: self.flags,
            validation: *validation,
            projection: *projection,
            pending: None,
            validated: false,
            message_count: 0,
            messages: Vec::new(),
            reply: None,
            attempted: false,
        }))
    }
}

#[cfg(target_os = "linux")]
struct MmsgMessage {
    vector: dreamvm_term::LexicalSocketIovPrefix,
    address: Option<socket2::SockAddr>,
    controls: Vec<u8>,
}

#[cfg(target_os = "linux")]
enum MmsgReply {
    Atom(&'static str),
    Pair(&'static str, &'static str),
    Sent(Vec<usize>),
    Badarg,
    SystemLimit,
}

#[cfg(target_os = "linux")]
struct MmsgContinuation {
    writer: MmsgWriter,
    flags: i32,
    validation: YieldingRootId,
    projection: YieldingRootId,
    pending: Option<YieldingRootId>,
    validated: bool,
    message_count: usize,
    messages: Vec<MmsgMessage>,
    reply: Option<MmsgReply>,
    attempted: bool,
}

#[cfg(target_os = "linux")]
impl MmsgContinuation {
    fn project_message(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        head: YieldingRootId,
    ) -> Result<Option<MmsgMessage>, YieldingResumeFailure> {
        let address = match context.socket_message_address(head)? {
            dreamvm_term::LexicalSocketField::Absent => None,
            dreamvm_term::LexicalSocketField::Invalid => {
                self.reply = Some(MmsgReply::Pair("invalid", "addr"));
                return Ok(None);
            }
            dreamvm_term::LexicalSocketField::Value(value) => {
                match selected_sendmsg_address(value) {
                    Ok(Some(value)) => Some(value),
                    Ok(None) => {
                        self.reply = Some(MmsgReply::Pair("invalid", "addr"));
                        return Ok(None);
                    }
                    Err(ExceptionSpec::SystemLimit) => {
                        return Err(YieldingResumeFailure::Allocation);
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                }
            }
        };
        let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
        let vector = match context.socket_message_iov_prefix(head, limit)? {
            dreamvm_term::LexicalSocketField::Value(value) => value,
            dreamvm_term::LexicalSocketField::Absent
            | dreamvm_term::LexicalSocketField::Invalid => {
                self.reply = Some(MmsgReply::Badarg);
                return Ok(None);
            }
        };
        let controls = match context.socket_message_controls(head)? {
            dreamvm_term::LexicalSocketField::Absent => Vec::new(),
            dreamvm_term::LexicalSocketField::Invalid => {
                self.reply = Some(MmsgReply::Pair("invalid", "ctrl"));
                return Ok(None);
            }
            dreamvm_term::LexicalSocketField::Value(value) => {
                let capacity = self
                    .writer
                    .slot
                    .otp
                    .lock()
                    .expect("socket options poisoned")
                    .wctrlsz;
                match selected_sendmsg_controls(value, capacity) {
                    Ok(Some(value)) => value,
                    Ok(None) => {
                        self.reply = Some(MmsgReply::Pair("invalid", "ctrl"));
                        return Ok(None);
                    }
                    Err(ExceptionSpec::SystemLimit) => {
                        return Err(YieldingResumeFailure::Allocation);
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                }
            }
        };
        Ok(Some(MmsgMessage {
            vector,
            address,
            controls,
        }))
    }

    fn attempt(&mut self) -> Result<(), YieldingResumeFailure> {
        if self.message_count == 0 {
            self.reply = Some(MmsgReply::Atom("ok"));
            return Ok(());
        }
        if self.attempted {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let mut batch = Vec::new();
        batch
            .try_reserve_exact(self.messages.len())
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        for message in &self.messages {
            batch.push(crate::raw_sockopt::SendMmsgMessage {
                chunks: &message.vector.chunks,
                address: message.address.as_ref(),
                control: &message.controls,
            });
        }
        use std::os::fd::AsRawFd;
        let result = {
            let state = self.writer.slot.state.lock().expect("socket slot poisoned");
            match &*state {
                SockState::Closed => {
                    self.reply = Some(MmsgReply::Pair("error", "closed"));
                    return Ok(());
                }
                SockState::Connecting(_)
                | SockState::Nonowning {
                    connecting: true, ..
                } => {
                    self.reply = Some(MmsgReply::Pair("invalid", "state"));
                    return Ok(());
                }
                SockState::Raw(socket) => {
                    crate::raw_sockopt::sendmmsg_ordinal(socket.as_raw_fd(), &batch, self.flags)
                }
                SockState::Udp(socket) => crate::raw_sockopt::sendmmsg_ordinal(
                    socket.as_fd().as_raw_fd(),
                    &batch,
                    self.flags,
                ),
                SockState::Listener(listener) => crate::raw_sockopt::sendmmsg_ordinal(
                    listener.as_fd().as_raw_fd(),
                    &batch,
                    self.flags,
                ),
                SockState::Nonowning { descriptor, .. } => {
                    crate::raw_sockopt::sendmmsg_ordinal(descriptor.0, &batch, self.flags)
                }
                SockState::Stream(stream) => {
                    let write = stream
                        .wr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(write) = write.as_ref() else {
                        self.reply = Some(MmsgReply::Pair("error", "closed"));
                        return Ok(());
                    };
                    crate::raw_sockopt::sendmmsg_ordinal(
                        write.as_fd().as_raw_fd(),
                        &batch,
                        self.flags,
                    )
                }
            }
        };
        self.save_attempt(result)
    }

    fn save_attempt(
        &mut self,
        result: Result<Vec<usize>, crate::raw_sockopt::SendMmsgFailure>,
    ) -> Result<(), YieldingResumeFailure> {
        if !matches!(
            &result,
            Err(crate::raw_sockopt::SendMmsgFailure::Allocation)
        ) {
            self.writer
                .slot
                .counters
                .lock()
                .expect("socket counters poisoned")
                .write_tries += 1;
        }
        match result {
            Err(crate::raw_sockopt::SendMmsgFailure::Allocation) => {
                Err(YieldingResumeFailure::Allocation)
            }
            Err(crate::raw_sockopt::SendMmsgFailure::Io(error)) if matches!(error.raw_os_error(), Some(code) if code == libc::EAGAIN || code == libc::EINTR) =>
            {
                self.writer
                    .slot
                    .counters
                    .lock()
                    .expect("socket counters poisoned")
                    .write_waits += 1;
                self.attempted = true;
                self.reply = Some(MmsgReply::Atom("select"));
                Ok(())
            }
            Err(crate::raw_sockopt::SendMmsgFailure::Io(error)) => {
                self.writer
                    .slot
                    .counters
                    .lock()
                    .expect("socket counters poisoned")
                    .write_fails += 1;
                self.attempted = true;
                self.reply = Some(MmsgReply::Pair("error", io_reason(&error)));
                Ok(())
            }
            Ok(written) => {
                self.attempted = true;
                self.reply = Some(MmsgReply::Sent(written));
                Ok(())
            }
        }
    }

    fn result_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        let reply = self
            .reply
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::ResultSelection)?;
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = match reply {
                MmsgReply::Atom(name) => builder.atom(Atom::known(name))?,
                MmsgReply::Pair(kind, reason) => {
                    let kind = builder.atom(Atom::known(kind))?;
                    let reason = builder.atom(Atom::known(reason))?;
                    builder.tuple(&[kind, reason])?
                }
                MmsgReply::Sent(written) => {
                    let partial = written
                        .iter()
                        .enumerate()
                        .any(|(index, length)| *length != self.messages[index].vector.byte_len);
                    if !partial {
                        builder.atom(Atom::known("ok"))?
                    } else {
                        let mut list = builder.nil()?;
                        for (index, length) in written.iter().enumerate().rev() {
                            if *length == self.messages[index].vector.byte_len {
                                continue;
                            }
                            let index = builder.small(index as i64)?;
                            let length = builder.signed_integer(*length as i64)?;
                            let pair = builder.tuple(&[index, length])?;
                            list = builder.cons(pair, list)?;
                        }
                        let ok = builder.atom(Atom::known("ok"))?;
                        builder.tuple(&[ok, list])?
                    }
                }
                MmsgReply::Badarg | MmsgReply::SystemLimit => {
                    return Err(RegionSetTermBuildRejection::ResultSelection);
                }
            };
            builder.select_result(result)
        })
    }

    fn terminal(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let installed = match self.reply.as_ref() {
            Some(MmsgReply::Badarg) => context.raise_badarg(),
            Some(MmsgReply::SystemLimit) => context.raise_system_limit(),
            Some(_) => {
                let plan = match self.result_plan() {
                    Ok(plan) => plan,
                    Err(
                        RegionSetTermBuildRejection::Allocation
                        | RegionSetTermBuildRejection::Capacity,
                    ) => return Ok(YieldingBifStep::Yielded { reductions: work }),
                    Err(_) => return Err(YieldingResumeFailure::Build),
                };
                context.return_prepared_term_plan(plan)
            }
            None => return Err(YieldingResumeFailure::BackendInvariant),
        };
        match installed {
            Ok(()) => {
                if matches!(self.reply.as_ref(), Some(MmsgReply::Atom("select"))) {
                    self.writer.arm();
                } else if self.attempted || !self.writer.already_current {
                    self.writer.finish();
                } else {
                    self.writer.release_on_drop = false;
                }
                Ok(YieldingBifStep::Complete {
                    reductions: work.max(1),
                })
            }
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: work }),
            Err(error) => Err(error),
        }
    }
}

#[cfg(target_os = "linux")]
impl YieldingBifContinuation for MmsgContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        while self.reply.is_none() && work < 64 {
            if !self.validated {
                if self.pending.is_none() {
                    match context.pop_list_root(self.validation) {
                        Ok(YieldingListCell::Cons { head }) => self.pending = Some(head),
                        Ok(YieldingListCell::Nil) => {
                            self.validated = true;
                            continue;
                        }
                        Ok(YieldingListCell::Improper) => {
                            self.reply = Some(MmsgReply::Badarg);
                            break;
                        }
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            return Ok(YieldingBifStep::Yielded { reductions: work });
                        }
                        Err(error) => return Err(error),
                    }
                }
                let head = self
                    .pending
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                match context.etf_term_class(head) {
                    Ok(dreamvm_term::LexicalTermClass::Map { .. }) => {}
                    Ok(_) => {
                        self.reply = Some(MmsgReply::Badarg);
                        break;
                    }
                    Err(
                        YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory,
                    ) => {
                        return Ok(YieldingBifStep::Yielded { reductions: work });
                    }
                    Err(error) => return Err(error),
                }
                let Some(count) = self.message_count.checked_add(1) else {
                    self.reply = Some(MmsgReply::SystemLimit);
                    break;
                };
                context.release_root(head)?;
                self.pending = None;
                self.message_count = count;
                work += 1;
                continue;
            }
            if self.message_count == 0 {
                self.reply = Some(MmsgReply::Atom("ok"));
                break;
            }
            if self.messages.len() == self.message_count.min(1024) {
                match self.attempt() {
                    Ok(()) => break,
                    Err(
                        YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory,
                    ) => {
                        return Ok(YieldingBifStep::Yielded { reductions: work });
                    }
                    Err(error) => return Err(error),
                }
            }
            if self.pending.is_none() {
                match context.pop_list_root(self.projection) {
                    Ok(YieldingListCell::Cons { head }) => self.pending = Some(head),
                    Ok(_) => return Err(YieldingResumeFailure::BackendInvariant),
                    Err(
                        YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory,
                    ) => {
                        return Ok(YieldingBifStep::Yielded { reductions: work });
                    }
                    Err(error) => return Err(error),
                }
            }
            let head = self
                .pending
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let message = match self.project_message(context, head) {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory) => {
                    return Ok(YieldingBifStep::Yielded { reductions: work });
                }
                Err(error) => return Err(error),
            };
            if self.messages.try_reserve(1).is_err() {
                return Ok(YieldingBifStep::Yielded { reductions: work });
            }
            context.release_root(head)?;
            self.pending = None;
            self.messages.push(message);
            work += 1;
            // Each message can own substantial address, IOV, and control
            // data. A single projection is the bounded unit for this slice.
            if self.messages.len() < self.message_count.min(1024) {
                return Ok(YieldingBifStep::Yielded { reductions: work });
            }
        }
        if self.reply.is_some() {
            self.terminal(context, work)
        } else {
            Ok(YieldingBifStep::Yielded {
                reductions: work.max(1),
            })
        }
    }
}
