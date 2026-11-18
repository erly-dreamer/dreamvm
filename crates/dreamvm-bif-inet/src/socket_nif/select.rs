//! Select registration, operation queues and readiness arming.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CancelSelectResult {
    Ok,
    SelectSent,
    NotFound,
}

/// Stop one readiness task and remove a select notification that has reached
/// native ingress but not yet the BEAM mailbox.
pub(super) fn cancel_select_registration(registration: &SelectRegistration) -> CancelSelectResult {
    let (result, abort) = {
        let mut state = registration
            .state
            .lock()
            .expect("select registration poisoned");
        let result = match std::mem::replace(&mut *state, SelectRegistrationState::Cancelled) {
            SelectRegistrationState::Waiting | SelectRegistrationState::WaitingReady(_) => {
                CancelSelectResult::Ok
            }
            SelectRegistrationState::Armed => CancelSelectResult::Ok,
            SelectRegistrationState::NotificationQueued(queued) => {
                registration.inbox.remove_where(|message| {
                    message.to == registration.owner && message.message.same_publication(&queued)
                });
                CancelSelectResult::SelectSent
            }
            SelectRegistrationState::Cancelled => CancelSelectResult::NotFound,
        };
        let abort = registration
            .abort
            .lock()
            .expect("select abort handle poisoned")
            .take();
        (result, abort)
    };
    if let Some(abort) = abort {
        abort.abort();
    }
    result
}

/// Install a spawned readiness task's abort handle without leaving a window in
/// which cancellation can miss it. Both this function and cancellation hold
/// the state lock while touching the handle. If cancellation won the race, the
/// newly-installed task is aborted immediately instead of leaking until the fd
/// happens to become ready.
pub(super) fn install_select_abort(registration: &SelectRegistration, abort: AbortHandle) {
    let state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    if matches!(&*state, SelectRegistrationState::Cancelled) {
        abort.abort();
    } else {
        *registration
            .abort
            .lock()
            .expect("select abort handle poisoned") = Some(abort);
    }
}

pub(super) fn new_select_registration_ref(
    handle: dreamvm_term::Ref,
    owner: Pid,
    active: bool,
) -> Arc<SelectRegistration> {
    let wake = socket_delivery::waker_for_pid(owner.clone());
    Arc::new(SelectRegistration {
        handle,
        owner,
        inbox: native_message_inbox::current_or_fallback(),
        wake,
        state: Mutex::new(if active {
            SelectRegistrationState::Armed
        } else {
            SelectRegistrationState::Waiting
        }),
        abort: Mutex::new(None),
    })
}

pub(super) fn select_notification_message(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) -> SelectQueuedMessage {
    {
        let event = match notification {
            SelectNotification::Select => SocketSelectEvent::Select {
                handle: registration.handle.clone(),
            },
            SelectNotification::Abort(reason) => SocketSelectEvent::Abort {
                handle: registration.handle.clone(),
                reason,
            },
        };
        OwnedMessageEnvelope::from_recipe(
            OwnedMessageBuildRecipe::SocketSelect { socket, event },
            StagedToken::Preserve,
            false,
            // erl_check_io.c sends enif_select readiness from am_system.
            dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("system")),
        )
    }
}

pub(super) fn publish_select_notification(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) {
    let message = select_notification_message(registration, socket, notification);
    registration.inbox.push(registration.owner.clone(), message);
    registration.wake.wake();
}

pub(super) fn queue_select_notification(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) {
    let detached = select_notification_message(registration, socket, notification);
    let mut state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    match &*state {
        SelectRegistrationState::Armed => {
            registration
                .inbox
                .push(registration.owner.clone(), detached.clone());
            *state = SelectRegistrationState::NotificationQueued(detached);
            registration.wake.wake();
        }
        SelectRegistrationState::Waiting => {
            *state = SelectRegistrationState::WaitingReady(detached);
        }
        _ => {}
    }
}

pub(super) const MAX_OPERATION_WAITERS: usize = 65_536;

pub(super) enum QueueAdmission {
    Active(Arc<SelectRegistration>),
    Waiting(Arc<SelectRegistration>),
    SystemLimit,
}

pub(super) fn activate_select_registration(registration: &SelectRegistration) {
    let mut state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    match std::mem::replace(&mut *state, SelectRegistrationState::Armed) {
        SelectRegistrationState::Waiting => {}
        SelectRegistrationState::WaitingReady(message) => {
            registration
                .inbox
                .push(registration.owner.clone(), message.clone());
            *state = SelectRegistrationState::NotificationQueued(message);
            registration.wake.wake();
        }
        other => *state = other,
    }
}

pub(super) fn promote_operation(
    queue: &mut OperationQueue,
    pending: &HashMap<RefKey, Arc<SelectRegistration>>,
) {
    queue.current = queue.waiting.pop_front();
    if let Some(key) = queue.current
        && let Some(registration) = pending.get(&key)
    {
        activate_select_registration(registration);
    }
}

pub(super) fn admit_operation_ref(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
) -> QueueAdmission {
    admit_operation_ref_with_sendfile(queue, pending, key, handle, owner, None)
}

pub(super) fn admit_writer_ref(
    slot: &Slot,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
) -> QueueAdmission {
    admit_operation_ref_with_sendfile(
        &slot.write_queue,
        &slot.pending_send,
        key,
        handle,
        owner,
        Some(&slot.active_sendfile),
    )
}

pub(super) fn admit_operation_ref_with_sendfile(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
    active_sendfile: Option<&Mutex<Option<ActiveSendfile>>>,
) -> QueueAdmission {
    let mut retired_source = None;
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    let admission = if let Some(current) = queue.current {
        if pending
            .get(&current)
            .is_some_and(|registration| registration.owner == owner)
        {
            if let Some(previous) = pending.remove(&current) {
                if let Some(active_sendfile) = active_sendfile {
                    let mut active = active_sendfile.lock().expect("active sendfile poisoned");
                    if active.as_ref().is_some_and(|active| {
                        active.key == current && Arc::ptr_eq(&active.registration, &previous)
                    }) {
                        retired_source = active.take();
                    }
                }
                cancel_select_registration(&previous);
            }
            let registration = new_select_registration_ref(handle, owner, true);
            pending.insert(key, Arc::clone(&registration));
            queue.current = Some(key);
            QueueAdmission::Active(registration)
        } else {
            // A process owns at most one request in a class. An early retry
            // replaces its queued handle just as a current-owner retry does.
            while let Some(index) = queue.waiting.iter().position(|key| {
                pending
                    .get(key)
                    .is_some_and(|registration| registration.owner == owner)
            }) {
                let replaced = queue.waiting.remove(index).expect("valid index");
                if let Some(previous) = pending.remove(&replaced) {
                    cancel_select_registration(&previous);
                }
            }
            if queue.waiting.len() >= MAX_OPERATION_WAITERS {
                return QueueAdmission::SystemLimit;
            }
            let registration = new_select_registration_ref(handle, owner, false);
            pending.insert(key, Arc::clone(&registration));
            queue.waiting.push_back(key);
            QueueAdmission::Waiting(registration)
        }
    } else {
        let registration = new_select_registration_ref(handle, owner, true);
        pending.insert(key, Arc::clone(&registration));
        queue.current = Some(key);
        QueueAdmission::Active(registration)
    };
    drop(pending);
    drop(queue);
    drop(retired_source);
    admission
}

pub(super) fn complete_operation(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: Option<&Pid>,
) {
    let Some(owner) = owner else { return };
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    let Some(current) = queue.current else { return };
    if pending
        .get(&current)
        .is_none_or(|registration| &registration.owner != owner)
    {
        return;
    }
    if let Some(registration) = pending.remove(&current) {
        cancel_select_registration(&registration);
    }
    promote_operation(&mut queue, &pending);
}

/// Repeating an operation from the same process replaces its previous select
/// registration. The public wrapper has consumed the prior select message on
/// an ordinary retry; removing native-ingress copies also closes the
/// early-retry race.
pub(super) fn retire_owner_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: Option<&Pid>,
) {
    let Some(owner) = owner else { return };
    let registrations: Vec<Arc<SelectRegistration>> = {
        let mut pending = pending.lock().expect("pending select poisoned");
        let keys: Vec<RefKey> = pending
            .iter()
            .filter_map(|(key, registration)| (&registration.owner == owner).then_some(*key))
            .collect();
        keys.into_iter()
            .filter_map(|key| pending.remove(&key))
            .collect()
    };
    for registration in registrations {
        cancel_select_registration(&registration);
    }
}

pub(super) fn take_owned_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: &RefKey,
    owner: Option<&Pid>,
) -> Option<Arc<SelectRegistration>> {
    let mut pending = pending.lock().expect("pending select poisoned");
    match pending.get(key) {
        Some(registration) if owner.is_some_and(|owner| owner == &registration.owner) => {
            pending.remove(key)
        }
        _ => None,
    }
}

pub(super) fn take_owned_queued_select(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: &RefKey,
    owner: Option<&Pid>,
) -> Option<Arc<SelectRegistration>> {
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    if pending
        .get(key)
        .is_none_or(|registration| owner != Some(&registration.owner))
    {
        return None;
    }
    let registration = pending.remove(key)?;
    if queue.current == Some(*key) {
        promote_operation(&mut queue, &pending);
    } else {
        queue.waiting.retain(|waiting| waiting != key);
    }
    Some(registration)
}

pub(super) fn reset_operation_queue(queue: &Mutex<OperationQueue>) {
    *queue.lock().expect("operation queue poisoned") = OperationQueue::default();
}

/// OTP's controller-down path silently retires the already-selected current
/// operation while aborting queued followers with `closed`. An explicit
/// `socket:close/1`, by contrast, aborts both current and queued registrations.
pub(super) fn stop_queue_on_controller_exit(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    socket_ref: &dreamvm_term::Ref,
) {
    let current = queue.lock().expect("operation queue poisoned").current;
    let registrations: Vec<(RefKey, Arc<SelectRegistration>)> = pending
        .lock()
        .expect("pending select poisoned")
        .drain()
        .collect();
    reset_operation_queue(queue);
    for (key, registration) in registrations {
        let result = cancel_select_registration(&registration);
        if Some(key) != current && result != CancelSelectResult::NotFound {
            publish_select_notification(
                &registration,
                socket_ref.clone(),
                SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom")),
            );
        }
    }
}

/// Finish one descriptor already removed from the VM registry by controller
/// exit. This also serves a transfer to a PID observed dead while the
/// registry lock is held. The caller retains the closed identity first.
pub(super) fn close_slot_after_controller_exit(slot: &Slot) {
    let notify_registry = {
        // A selected close or dead-controller transfer claims this same flag
        // under the descriptor lock before releasing its prepared Del. The
        // cleanup winner alone emits a caller-free notice. The option itself
        // remains observable after close (OTP esock_getopt_otp_use_registry).
        let _state = slot.state.lock().expect("socket slot poisoned");
        !slot.closing.swap(true, Ordering::AcqRel)
            && slot.registry.use_registry.load(Ordering::Acquire)
    };
    stop_queue_on_controller_exit(
        &slot.accept_queue,
        &slot.pending_accept,
        &slot.registry.socket_ref,
    );
    stop_all_select(&slot.pending_connect, &slot.registry.socket_ref, true);
    stop_queue_on_controller_exit(
        &slot.read_queue,
        &slot.pending_recv,
        &slot.registry.socket_ref,
    );
    stop_all_select(&slot.pending_recvfrom, &slot.registry.socket_ref, true);
    stop_all_select(&slot.pending_recvmsg, &slot.registry.socket_ref, true);
    stop_queue_on_controller_exit(
        &slot.write_queue,
        &slot.pending_send,
        &slot.registry.socket_ref,
    );
    slot.active_sendfile
        .lock()
        .expect("active sendfile poisoned")
        .take();
    close_slot_state(slot);
    if notify_registry {
        notify_socket_registry(
            &slot.registry.registry_inbox,
            "del",
            &slot.registry.socket_ref,
        );
    }
}

pub(super) fn retire_owner_operation(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: &Pid,
) {
    retire_owner_operation_with_sendfile(queue, pending, owner, None);
}

pub(super) fn retire_writer_for_owner(slot: &Slot, owner: &Pid) {
    retire_owner_operation_with_sendfile(
        &slot.write_queue,
        &slot.pending_send,
        owner,
        Some(&slot.active_sendfile),
    );
}

pub(super) fn retire_owner_operation_with_sendfile(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: &Pid,
    active_sendfile: Option<&Mutex<Option<ActiveSendfile>>>,
) {
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    let keys: Vec<RefKey> = pending
        .iter()
        .filter_map(|(key, registration)| (registration.owner == *owner).then_some(*key))
        .collect();
    let removed_current = queue.current.is_some_and(|current| keys.contains(&current));
    queue.waiting.retain(|key| !keys.contains(key));
    let registrations: Vec<_> = keys
        .into_iter()
        .filter_map(|key| pending.remove(&key))
        .collect();
    let retired_source = active_sendfile.and_then(|active_sendfile| {
        let mut active = active_sendfile.lock().expect("active sendfile poisoned");
        if active.as_ref().is_some_and(|active| {
            registrations
                .iter()
                .any(|registration| Arc::ptr_eq(registration, &active.registration))
        }) {
            active.take()
        } else {
            None
        }
    });
    if removed_current {
        promote_operation(&mut queue, &pending);
    }
    drop(pending);
    drop(queue);
    drop(retired_source);
    for registration in registrations {
        cancel_select_registration(&registration);
    }
}

pub(super) fn stop_all_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    socket_ref: &dreamvm_term::Ref,
    notify_abort: bool,
) {
    let registrations: Vec<Arc<SelectRegistration>> = pending
        .lock()
        .expect("pending select poisoned")
        .drain()
        .map(|(_, registration)| registration)
        .collect();
    for registration in registrations {
        let result = cancel_select_registration(&registration);
        if notify_abort && result != CancelSelectResult::NotFound {
            publish_select_notification(
                &registration,
                socket_ref.clone(),
                SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom")),
            );
        }
    }
}

pub(super) fn arm_ordinal_ready(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    descriptor: socket_descriptor::Nonowning,
    write: bool,
    connect_slot: Option<Arc<Slot>>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let readiness = socket_descriptor::Readiness::new(descriptor, write)
        .and_then(tokio::io::unix::AsyncFd::new);
    let readiness = match readiness {
        Ok(readiness) => readiness,
        Err(error) => {
            if let Some(slot) = &connect_slot {
                reset_cancelled_connect(slot);
            }
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = loop {
            let mut guard = match readiness.readable().await {
                Ok(guard) => guard,
                Err(error) => break select_abort_reason(&error),
            };
            match readiness.get_ref().ready() {
                Ok(true) => break SelectNotification::Select,
                Ok(false) => guard.clear_ready(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => break select_abort_reason(&error),
            }
        };
        if matches!(&notification, SelectNotification::Abort(_))
            && let Some(slot) = &connect_slot
        {
            reset_cancelled_connect(slot);
        }
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[derive(Clone)]
pub(super) enum SelectedListener {
    Owned(Arc<ModernListener>),
    Nonowning(socket_descriptor::Nonowning, SockDomain),
}

pub(super) fn arm_queued_accept_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    listener: SelectedListener,
) {
    let listener = match listener {
        SelectedListener::Owned(listener) => listener,
        SelectedListener::Nonowning(descriptor, _) => {
            arm_ordinal_ready(socket_ref, registration, descriptor, false, None);
            return;
        }
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    // Tokio's listener API combines readiness and `accept(2)`. A duplicated
    // descriptor registered with `AsyncFd` gives us OTP's non-consuming read
    // select instead: cancelling this task leaves the connection backlog
    // untouched, and the public retry remains the only place that accepts.
    let readiness_socket = match socket2::SockRef::from(listener.as_ref()).try_clone() {
        Ok(socket) => socket,
        Err(error) => {
            queue_select_notification(
                &registration,
                socket_ref.clone(),
                select_abort_reason(&error),
            );
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(
                &registration,
                socket_ref.clone(),
                select_abort_reason(&error),
            );
            return;
        }
    };

    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.readable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

pub(super) fn arm_selected_connect_ready(
    slot: Arc<Slot>,
    registration: Arc<SelectRegistration>,
    readiness_socket: io::Result<socket2::Socket>,
) {
    slot.write_selected.store(true, Ordering::Release);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let socket_ref = slot.registry.socket_ref.clone();
    let readiness_socket = match readiness_socket {
        Ok(socket) => socket,
        Err(error) => {
            reset_cancelled_connect(&slot);
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            reset_cancelled_connect(&slot);
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => {
                reset_cancelled_connect(&slot);
                select_abort_reason(&error)
            }
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

/// A selected reader waits on a duplicate descriptor rather than holding the
/// stream read-half mutex. A FIFO successor can therefore observe readiness
/// early without preventing the active reader's retry from calling `recv(2)`.
pub(super) fn arm_selected_recv_ready(slot: &Arc<Slot>, registration: Arc<SelectRegistration>) {
    let ordinal = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Nonowning { descriptor, .. } => Some(*descriptor),
            _ => None,
        }
    };
    if let Some(descriptor) = ordinal {
        arm_ordinal_ready(
            slot.registry.socket_ref.clone(),
            registration,
            descriptor,
            false,
            None,
        );
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let socket_ref = slot.registry.socket_ref.clone();
    let readiness_fd = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => {
                if let Some(control) = &stream.control {
                    control.as_fd().try_clone_to_owned().map(Some)
                } else {
                    let write = stream
                        .wr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(write) = write.as_ref() {
                        write.as_fd().try_clone_to_owned().map(Some)
                    } else {
                        match stream.rd.try_lock() {
                            Ok(read) => read.as_fd().try_clone_to_owned().map(Some),
                            Err(_) => Err(io::ErrorKind::WouldBlock.into()),
                        }
                    }
                }
            }
            SockState::Raw(socket) => socket.as_fd().try_clone_to_owned().map(Some),
            SockState::Udp(socket) => socket.as_fd().try_clone_to_owned().map(Some),
            SockState::Listener(listener) => listener.as_fd().try_clone_to_owned().map(Some),
            SockState::Closed => Ok(None),
            _ => Err(io::ErrorKind::NotConnected.into()),
        }
    };
    let readiness_fd = match readiness_fd {
        Ok(Some(fd)) => fd,
        Ok(None) => {
            queue_select_notification(&registration, socket_ref, select_closed());
            return;
        }
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_fd) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.readable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

pub(super) enum SelectedWriter {
    Owned(Arc<Mutex<Option<ModernWriteHalf>>>),
    Datagram(Arc<ModernDatagram>),
    Nonowning(socket_descriptor::Nonowning),
}

pub(super) fn arm_queued_send_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    wr: SelectedWriter,
) {
    if let SelectedWriter::Nonowning(descriptor) = &wr {
        arm_ordinal_ready(socket_ref, registration, *descriptor, true, None);
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let readiness_socket = match wr {
        SelectedWriter::Nonowning(descriptor) => {
            arm_ordinal_ready(socket_ref, registration, descriptor, true, None);
            return;
        }
        SelectedWriter::Datagram(socket) => socket.as_fd().try_clone_to_owned(),
        SelectedWriter::Owned(wr) => {
            let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match write.as_ref() {
                Some(half) => half.as_fd().try_clone_to_owned(),
                None => {
                    queue_select_notification(&registration, socket_ref, select_closed());
                    return;
                }
            }
        }
    };
    let readiness_socket = match readiness_socket {
        Ok(socket) => socket,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}
