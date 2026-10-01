//! Selected sendfile leaves sharing the socket's sole writer FIFO.
//!
//! The actual file resource crosses writer admission before the scheduler
//! duplicates it on the bounded blocking pool. Only the exact admitted writer
//! may publish the resulting descriptor into its socket continuation.

use super::*;
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, TrapCompletion};
use dreamvm_process::ProcessBifContext;
use dreamvm_resources::sendfile_duplication::SelectedSendfileDuplicationFailure;

struct WriterReservation {
    slot: Arc<Slot>,
    key: RefKey,
    registration: Arc<SelectRegistration>,
    retained: AtomicBool,
}

impl WriterReservation {
    fn current(&self, queue: &OperationQueue, pending: &HashMap<RefKey, Arc<SelectRegistration>>) -> bool {
        queue.current == Some(self.key)
            && pending.get(&self.key).is_some_and(|actual| Arc::ptr_eq(actual, &self.registration))
    }

    fn release(&self, failure: Option<&'static str>) {
        let (registration, mut waiting, mut followers) = {
            let mut queue = self.slot.write_queue.lock().expect("write queue poisoned");
            let mut pending = self.slot.pending_send.lock().expect("pending send poisoned");
            if !self.current(&queue, &pending) {
                return;
            }
            let registration = pending.remove(&self.key);
            let (waiting, followers) = if failure.is_some() {
                queue.current = None;
                (std::mem::take(&mut queue.waiting), std::mem::take(&mut *pending))
            } else {
                promote_operation(&mut queue, &pending);
                (VecDeque::new(), HashMap::new())
            };
            let mut active = self.slot.active_sendfile.lock().expect("active sendfile poisoned");
            if active.as_ref().is_some_and(|active| Arc::ptr_eq(&active.registration, &self.registration)) {
                drop(active.take());
            }
            (registration, waiting, followers)
        };
        if let Some(registration) = registration {
            cancel_select_registration(&registration);
        }
        if let Some(reason) = failure {
            let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno is an atom");
            while let Some(key) = waiting.pop_front() {
                if let Some(registration) = followers.remove(&key) {
                    cancel_select_registration(&registration);
                    publish_select_notification(&registration, self.slot.registry.socket_ref.clone(), SelectNotification::Abort(reason.clone()));
                }
            }
            for (_, registration) in followers {
                cancel_select_registration(&registration);
            }
        }
    }
}

impl Drop for WriterReservation {
    fn drop(&mut self) {
        if !self.retained.load(Ordering::Acquire) {
            self.release(None);
        }
    }
}

#[derive(Clone, Copy)]
enum Terminal {
    Complete(u64),
    Select(u64),
    Error(&'static str),
    InvalidFile,
}

struct SendfileRecipe {
    reservation: Arc<WriterReservation>,
    terminal: Terminal,
}

impl ResumeRecipe for SendfileRecipe {
    fn resume(self: Box<Self>, context: &mut ResumeContext<'_>) -> Result<ResumeDisposition, ResumeFailure> {
        let terminal = self.terminal;
        let retry = Box::new(Self { reservation: Arc::clone(&self.reservation), terminal });
        let disposition = context.return_term_or_retry(retry, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = match terminal {
                Terminal::Complete(bytes) | Terminal::Select(bytes) => {
                    let tag = builder.atom(Atom::known(match terminal {
                        Terminal::Complete(_) => "ok",
                        _ => "select",
                    }))?;
                    let bytes = builder.unsigned_integer(bytes)?;
                    builder.tuple(&[tag, bytes])?
                }
                Terminal::Error(reason) => {
                    let tag = builder.atom(Atom::known("error"))?;
                    let reason = builder.atom(Atom::known(reason))?;
                    builder.tuple(&[tag, reason])?
                }
                Terminal::InvalidFile => {
                    let tag = builder.atom(Atom::known("error"))?;
                    let invalid = builder.atom(Atom::known("invalid"))?;
                    let efile = builder.atom(Atom::known("efile"))?;
                    let reason = builder.tuple(&[invalid, efile])?;
                    builder.tuple(&[tag, reason])?
                }
            };
            builder.select_result(result)
        })?;
        if disposition.returned() {
            if matches!(terminal, Terminal::Select(_)) {
                let queue = self.reservation.slot.write_queue.lock().expect("write queue poisoned");
                let pending = self.reservation.slot.pending_send.lock().expect("pending send poisoned");
                if self.reservation.current(&queue, &pending) {
                    self.reservation.retained.store(true, Ordering::Release);
                    self.reservation.slot.write_selected.store(true, Ordering::Release);
                    drop(pending);
                    drop(queue);
                    arm_queued_sendto_ready_ref(&self.reservation.slot, Arc::clone(&self.reservation.registration));
                }
            } else {
                let failure = match terminal {
                    Terminal::Error(reason) => Some(reason),
                    Terminal::InvalidFile => Some("einval"),
                    _ => None,
                };
                self.reservation.release(failure);
            }
        }
        Ok(disposition)
    }
}

fn attempt(reservation: &WriterReservation, file: Arc<OwnedFd>, offset: i64, count: usize) -> Terminal {
    let state = reservation.slot.state.lock().expect("socket slot poisoned");
    let queue = reservation.slot.write_queue.lock().expect("write queue poisoned");
    let pending = reservation.slot.pending_send.lock().expect("pending send poisoned");
    if matches!(&*state, SockState::Closed) || !reservation.current(&queue, &pending) {
        return Terminal::Error("closed");
    }
    let outcome = sendfile_now(reservation.slot.primary_fd, file.as_fd(), offset, count);
    let mut active = reservation.slot.active_sendfile.lock().expect("active sendfile poisoned");
    match outcome {
        Terminal::Select(_) => {
            *active = Some(ActiveSendfile {
                file_fd: file,
                owner: Some(reservation.registration.owner.clone()),
                key: reservation.key,
                registration: Arc::clone(&reservation.registration),
            });
        }
        _ => { drop(active.take()); }
    }
    outcome
}

fn sendfile_now(fd: i32, file: BorrowedFd<'_>, offset: i64, count: usize) -> Terminal {
    const CHUNK: usize = 128 * 1024;
    let remaining = if count == 0 && offset >= 0 {
        match rustix::fs::fstat(file) {
            Ok(stat) => u64::try_from(stat.st_size).unwrap_or(0).saturating_sub(offset as u64),
            Err(error) => return Terminal::Error(io_reason(&io::Error::from(error))),
        }
    } else if count == 0 {
        CHUNK as u64
    } else {
        count as u64
    };
    // Even an empty source must validate the output ordinal in the kernel.
    let want = if remaining == 0 { CHUNK } else { remaining.min(CHUNK as u64) as usize };
    let mut offset = offset;
    loop {
        match crate::raw_sockopt::sendfile_ordinal(fd, file, &mut offset, want) {
            Ok(0) => return Terminal::Complete(0),
            Ok(bytes) if bytes as u64 == remaining => return Terminal::Complete(bytes as u64),
            Ok(bytes) => return Terminal::Select(bytes as u64),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Terminal::Select(0),
            Err(error) => return Terminal::Error(io_reason(&error)),
        }
    }
}

fn integer(args: BifArgs<'_>, ordinal: usize) -> Result<TermIntegerSignMagnitude, ExceptionSpec> {
    match args.with_term_ref(ordinal, |term| term.integer_sign_magnitude()) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        _ => Err(ExceptionSpec::RustPanic),
    }
}

fn range(args: BifArgs<'_>) -> Result<(i64, usize), Result<usize, ExceptionSpec>> {
    let offset = integer(args, 2).map_err(Err)?;
    let count = integer(args, 3).map_err(Err)?;
    if matches!(offset, TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger)
        || matches!(count, TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger)
    {
        return Err(Err(ExceptionSpec::Badarg));
    }
    let offset = match offset {
        TermIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).map_err(|_| Ok(2))?,
        TermIntegerSignMagnitude::Negative(value) if value == 1_u64 << 63 => i64::MIN,
        TermIntegerSignMagnitude::Negative(value) => -i64::try_from(value).map_err(|_| Ok(2))?,
        TermIntegerSignMagnitude::PositiveOverflow | TermIntegerSignMagnitude::NegativeOverflow => return Err(Ok(2)),
        _ => return Err(Err(ExceptionSpec::Badarg)),
    };
    if (offset as libc::off_t) as i64 != offset {
        return Err(Ok(2));
    }
    let count = match count {
        TermIntegerSignMagnitude::Nonnegative(value) => usize::try_from(value).map_err(|_| Ok(3))?,
        TermIntegerSignMagnitude::Negative(_) | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow => return Err(Ok(3)),
        _ => return Err(Err(ExceptionSpec::Badarg)),
    };
    Ok((offset, count))
}

fn start<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>, continuation: bool) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_socket_raise(call, ExceptionSpec::RustPanic);
    }
    let (offset, count) = match range(args) {
        Ok(range) => range,
        Err(Ok(ordinal)) => return selected_socket_integer_range(call, args, ordinal),
        Err(Err(exception)) => return selected_socket_raise(call, exception),
    };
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
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_) | SockState::Nonowning { connecting: true, .. } => return invalid_state(call, args),
            _ => {}
        }
    }
    let source = if continuation {
        None
    } else {
        match args.with_term_ref(4, |value| value.retain_resource()) {
            Ok(Ok(Some(source))) => Some(source),
            Ok(Ok(None)) => match selected_select_handle_arg(args, 4) {
                Ok(Some(_)) => None,
                Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
                Err(exception) => return selected_socket_raise(call, exception),
            },
            Ok(Err(RegionSetTermProjectionRejection::Allocation)) => return selected_socket_raise(call, ExceptionSpec::SystemLimit),
            _ => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        }
    };
    let retained_file = if continuation {
        let queue = slot.write_queue.lock().expect("write queue poisoned");
        let pending = slot.pending_send.lock().expect("pending send poisoned");
        let active = slot.active_sendfile.lock().expect("active sendfile poisoned");
        let Some(active) = active.as_ref().filter(|active| {
            active.owner.as_ref() == Some(caller) && queue.current == Some(active.key)
                && pending.get(&active.key).is_some_and(|registration| Arc::ptr_eq(registration, &active.registration))
        }) else {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        };
        Some(Arc::clone(&active.file_fd))
    } else {
        if slot.active_sendfile.lock().expect("active sendfile poisoned").as_ref().is_some_and(|active| active.owner.as_ref() == Some(caller)) {
            return invalid_state(call, args);
        }
        None
    };
    let registration = match admit_writer_ref(&slot, handle_key, handle, caller.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = call.return_atom(args, Atom::known("select"));
            match outcome {
                Ok(outcome) => {
                    slot.write_selected.store(true, Ordering::Release);
                    arm_queued_sendto_ready_ref(&slot, registration);
                    return outcome;
                }
                Err(failure) => {
                    if let Some(registration) = take_owned_queued_select(&slot.write_queue, &slot.pending_send, &handle_key, Some(caller)) {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            }
        }
        QueueAdmission::SystemLimit => return selected_open_result(call, args, "error", "system_limit"),
        QueueAdmission::Active(registration) => registration,
    };
    let reservation = Arc::new(WriterReservation { slot, key: handle_key, registration, retained: AtomicBool::new(false) });
    if let Some(file) = retained_file {
        let terminal = attempt(&reservation, file, offset, count);
        return dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
            TrapCompletion::Resume(Box::new(SendfileRecipe { reservation, terminal }))
        }));
    }
    let Some(source) = source else {
        return dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
            TrapCompletion::Resume(Box::new(SendfileRecipe { reservation, terminal: Terminal::InvalidFile }))
        }));
    };
    let wait = match process.select_sendfile_duplication(source) {
        Ok(wait) => wait,
        Err(_) => return selected_socket_raise(call, ExceptionSpec::SystemLimit),
    };
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let terminal = match wait.wait().await {
            Ok(Some(Ok(file))) => attempt(&reservation, Arc::new(file), offset, count),
            Ok(Some(Err(SelectedSendfileDuplicationFailure::InvalidResource))) => Terminal::InvalidFile,
            Ok(Some(Err(SelectedSendfileDuplicationFailure::NotController))) => Terminal::Error("einval"),
            Ok(Some(Err(SelectedSendfileDuplicationFailure::Host(error)))) => Terminal::Error(io_reason(&error)),
            Ok(Some(Err(SelectedSendfileDuplicationFailure::Cancelled))) | Ok(None) => Terminal::Error("closed"),
            Err(_) => Terminal::Error("system_limit"),
        };
        TrapCompletion::Resume(Box::new(SendfileRecipe { reservation, terminal }))
    }))
}

fn invalid_state<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let state = builder.atom(Atom::known("state"))?;
        let reason = builder.tuple(&[invalid, state])?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    }).unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Start sendfile after writer admission and off-scheduler source duplication.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_sendfile", arity = 5, cost = 15, visibility = "private_nif", wants_process = true)]
pub fn nif_sendfile_5_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    start(caller, call, args, process, false)
}

/// Continue the exact retained sendfile writer without duplicating its source.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_sendfile", arity = 4, cost = 15, visibility = "private_nif", wants_process = true)]
pub fn nif_sendfile_4_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    start(caller, call, args, process, true)
}

/// Retire the socket's duplicated source on OTP's deferred-close request.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_sendfile", arity = 1, cost = 1, visibility = "private_nif")]
pub fn nif_sendfile_1_selected<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else { return selected_socket_raise(call, ExceptionSpec::SystemLimit); };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            invalid_state(call, args)
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let source = slot.active_sendfile.lock().expect("active sendfile poisoned").take();
    if source.is_none() {
        return invalid_state(call, args);
    }
    drop(source);
    call.return_atom(args, Atom::known("ok")).unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}
