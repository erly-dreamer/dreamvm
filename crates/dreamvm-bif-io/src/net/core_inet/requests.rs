//! Per-socket request queues: one current reader, writer, and acceptor at a
//! time, with later callers waiting their turn in arrival order.
//!
//! OTP: `prim_socket_nif.c` `currentReader`/`readersQ`, `currentWriter`/
//! `writersQ`, `currentAcceptor`/`acceptorsQ`, and `esock_activate_next_*`;
//! `unix_socket_syncio.c` `recv_check_entry`, `send_check_writer`,
//! `recv_update_current_reader`, `recv_error_current_reader`, and
//! `send_error_waiting_writers`.
//!
//! A process that calls while another holds the turn is queued and answered
//! `select` without touching the descriptor. When the current requestor
//! finishes without arming another select, the next one in the queue becomes
//! current and gets a select armed for it, so only it is told when the
//! descriptor is ready. A failure instead aborts every waiting requestor
//! with the failure's reason.

use std::collections::VecDeque;

use super::*;

/// Which queue an operation joins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CoreRequestKind {
    Reader,
    Writer,
    Acceptor,
}

impl CoreRequestKind {
    fn interest(self) -> CoreIoInterest {
        match self {
            Self::Reader | Self::Acceptor => CoreIoInterest::Read,
            Self::Writer => CoreIoInterest::Write,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Requestor {
    pid: RawWord,
    select_ref: u64,
}

#[derive(Debug, Default)]
struct Queue {
    current: Option<Requestor>,
    /// Whether the current requestor has a select armed (or already sent)
    /// for its operation, so it keeps the turn when its call returns.
    armed: bool,
    /// Whether the current requestor's transfer runs off the scheduler. The
    /// turn then stays with it, even past its exit, until the transfer stops.
    held: bool,
    waiting: VecDeque<Requestor>,
}

impl Queue {
    fn len(&self) -> u64 {
        u64::from(self.current.is_some()) + self.waiting.len() as u64
    }

    /// Passes the turn to the next waiting requestor, returning the select to
    /// arm for it.
    fn activate_next(&mut self, kind: CoreRequestKind) -> Option<CorePendingSelect> {
        self.current = self.waiting.pop_front();
        self.armed = self.current.is_some();
        self.current.map(|next| CorePendingSelect {
            caller_pid: next.pid,
            interest: kind.interest(),
            select_ref: next.select_ref,
        })
    }
}

/// The three queues of one socket.
#[derive(Debug, Default)]
pub(super) struct CoreRequestQueues {
    readers: Queue,
    writers: Queue,
    acceptors: Queue,
}

/// How an operation may proceed.
pub(super) enum CoreRequestEntry {
    /// The caller holds the turn.
    Proceed,
    /// Another process holds it; the caller now waits in the queue.
    Queued,
    /// The caller is already waiting in the queue.
    AlreadyQueued,
}

/// The result of cancelling a request.
pub(super) enum CoreRequestCancel {
    NotFound,
    /// A waiting request left the queue.
    Unqueued,
    /// The current request ended and the turn passed on.
    Current,
}

/// A queue change and the select it arms for the requestor that now holds
/// the turn. [`CoreSocketResource::update_requests`] arms it before the queue
/// lock is released.
pub(super) type CoreRequestChange<R> = (R, Option<CorePendingSelect>);

impl CoreRequestQueues {
    fn queue(&mut self, kind: CoreRequestKind) -> &mut Queue {
        match kind {
            CoreRequestKind::Reader => &mut self.readers,
            CoreRequestKind::Writer => &mut self.writers,
            CoreRequestKind::Acceptor => &mut self.acceptors,
        }
    }

    fn queues(&mut self) -> [(CoreRequestKind, &mut Queue); 3] {
        [
            (CoreRequestKind::Reader, &mut self.readers),
            (CoreRequestKind::Writer, &mut self.writers),
            (CoreRequestKind::Acceptor, &mut self.acceptors),
        ]
    }

    /// Whether a process other than `pid` holds the `kind` turn.
    pub(super) fn held_by_other(&mut self, kind: CoreRequestKind, pid: RawWord) -> bool {
        self.queue(kind).current.is_some_and(|c| c.pid != pid)
    }

    pub(super) fn enter(
        &mut self,
        kind: CoreRequestKind,
        pid: RawWord,
        select_ref: u64,
    ) -> CoreRequestEntry {
        let queue = self.queue(kind);
        match queue.current {
            Some(current) if current.pid != pid => {
                if queue.waiting.iter().any(|w| w.pid == pid) {
                    CoreRequestEntry::AlreadyQueued
                } else {
                    queue.waiting.push_back(Requestor { pid, select_ref });
                    CoreRequestEntry::Queued
                }
            }
            _ => {
                queue.current = Some(Requestor { pid, select_ref });
                queue.armed = false;
                CoreRequestEntry::Proceed
            }
        }
    }

    /// Records that the operation `select_ref` armed a select.
    pub(super) fn mark_armed(&mut self, select_ref: u64) {
        for (_, queue) in self.queues() {
            if queue.current.is_some_and(|c| c.select_ref == select_ref) {
                queue.armed = true;
            }
        }
    }

    /// Whether `pid` waits in the `kind` queue.
    pub(super) fn is_waiting(&mut self, kind: CoreRequestKind, pid: RawWord) -> bool {
        self.queue(kind).waiting.iter().any(|w| w.pid == pid)
    }

    /// Ends `pid`'s call made with `select_ref` (`None` for a `zero` poll,
    /// which always gives up the turn). A call that armed a select keeps the
    /// turn; otherwise it passes on, or on `failed` every waiting requestor is
    /// returned for an abort.
    pub(super) fn finish(
        &mut self,
        kind: CoreRequestKind,
        pid: RawWord,
        select_ref: Option<u64>,
        failed: bool,
    ) -> CoreRequestChange<Vec<CorePendingSelect>> {
        let queue = self.queue(kind);
        let holds = queue.current.is_some_and(|c| {
            c.pid == pid && select_ref.is_none_or(|select_ref| c.select_ref == select_ref)
        });
        if holds {
            queue.held = false;
        }
        if !holds || (select_ref.is_some() && queue.armed) {
            return (Vec::new(), None);
        }
        if failed {
            queue.current = None;
            queue.armed = false;
            let abort = queue
                .waiting
                .drain(..)
                .map(|w| CorePendingSelect {
                    caller_pid: w.pid,
                    interest: kind.interest(),
                    select_ref: w.select_ref,
                })
                .collect();
            return (abort, None);
        }
        (Vec::new(), queue.activate_next(kind))
    }

    /// Cancels `pid`'s `kind` request `select_ref`, as `essio_cancel_recv`,
    /// `_send`, and `_accept` do: the current requestor's own operation ends
    /// its turn; another process's waiting one leaves the queue. Without a
    /// scope, any queue's request with that handle is cancelled.
    pub(super) fn cancel(
        &mut self,
        scope: Option<(CoreRequestKind, RawWord)>,
        select_ref: u64,
    ) -> CoreRequestChange<CoreRequestCancel> {
        for (kind, queue) in self.queues() {
            if scope.is_some_and(|(scoped, _)| scoped != kind) {
                continue;
            }
            let caller = scope.map(|(_, pid)| pid);
            if let Some(current) = queue.current
                && caller.is_none_or(|pid| pid == current.pid)
            {
                if current.select_ref == select_ref {
                    return (CoreRequestCancel::Current, queue.activate_next(kind));
                }
                if caller.is_some() {
                    return (CoreRequestCancel::NotFound, None);
                }
            }
            if let Some(at) = queue
                .waiting
                .iter()
                .position(|w| w.select_ref == select_ref && caller.is_none_or(|pid| pid == w.pid))
            {
                queue.waiting.remove(at);
                return (CoreRequestCancel::Unqueued, None);
            }
        }
        (CoreRequestCancel::NotFound, None)
    }

    /// Keeps `pid`'s `kind` turn while its transfer runs off the scheduler.
    pub(super) fn hold(&mut self, kind: CoreRequestKind, pid: RawWord) {
        let queue = self.queue(kind);
        if queue.current.is_some_and(|c| c.pid == pid) {
            queue.held = true;
        }
    }

    /// Passes on `pid`'s held `kind` turn once its transfer stopped without
    /// the caller (which exited, or whose job the pool refused).
    pub(super) fn release_held(
        &mut self,
        kind: CoreRequestKind,
        pid: RawWord,
    ) -> CoreRequestChange<()> {
        let queue = self.queue(kind);
        if !queue.held || queue.current.is_none_or(|c| c.pid != pid) {
            return ((), None);
        }
        queue.held = false;
        ((), queue.activate_next(kind))
    }

    /// Forgets a dead process, passing on any turn it held unless a transfer
    /// it started still runs.
    pub(super) fn drop_pid(&mut self, pid: RawWord) -> Vec<CorePendingSelect> {
        let mut activate = Vec::new();
        for (kind, queue) in self.queues() {
            queue.waiting.retain(|w| w.pid != pid);
            if !queue.held && queue.current.is_some_and(|c| c.pid == pid) {
                activate.extend(queue.activate_next(kind));
            }
        }
        activate
    }

    /// Empties every queue on close, returning the waiting requestors to
    /// abort. A current requestor is aborted only through a select still
    /// pending for it; one already told of readiness learns of the close
    /// from its next call, as in OTP's `do_stop`.
    pub(super) fn take_waiting(&mut self) -> Vec<CorePendingSelect> {
        let mut waiting = Vec::new();
        for (kind, queue) in self.queues() {
            queue.current = None;
            queue.armed = false;
            queue.held = false;
            waiting.extend(queue.waiting.drain(..).map(|w| CorePendingSelect {
                caller_pid: w.pid,
                interest: kind.interest(),
                select_ref: w.select_ref,
            }));
        }
        waiting
    }

    /// `num_readers`, `num_writers`, and `num_acceptors`.
    pub(super) fn counts(&self) -> (u64, u64, u64) {
        (self.readers.len(), self.writers.len(), self.acceptors.len())
    }
}

/// Runs a read, write, or accept operation `body` under the socket's request
/// queue for `kind`.
pub(super) fn queued_request<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    kind: CoreRequestKind,
    sock_v: BifVal<'call>,
    ref_v: BifVal<'call>,
    body: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>) -> BifRet<'call>,
) -> BifRet<'call> {
    queued_request_parking(env, kind, sock_v, ref_v, |env| {
        RequestBody::Finished(body(env))
    })
}

/// How a queued operation's body ended.
pub(super) enum RequestBody<'call> {
    /// The operation finished; the queue moves on now.
    Finished(BifRet<'call>),
    /// The caller parked on a dirty job, keeping its turn; the job's finisher
    /// calls [`finish_parked_request`].
    Parked(BifRet<'call>),
}

impl<'call> RequestBody<'call> {
    fn into_ret(self) -> BifRet<'call> {
        match self {
            Self::Finished(ret) | Self::Parked(ret) => ret,
        }
    }
}

/// [`queued_request`] for a `body` that may park its caller on a dirty job.
pub(super) fn queued_request_parking<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    kind: CoreRequestKind,
    sock_v: BifVal<'call>,
    ref_v: BifVal<'call>,
    body: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>) -> RequestBody<'call>,
) -> BifRet<'call> {
    let Ok((id, res)) = resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) else {
        return body(env).into_ret();
    };
    let pid = env.self_pid;
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    if select_ref.is_none() {
        // Only a reader's `zero` poll takes part without a handle.
        if kind != CoreRequestKind::Reader || !atom_eq(env.atoms, ref_v.raw(), "zero") {
            return body(env).into_ret();
        }
        let (waiting, held_by_other) = {
            let mut requests = res.requests();
            (
                requests.is_waiting(kind, pid),
                requests.held_by_other(kind, pid),
            )
        };
        if waiting {
            return raise_invalid_state(env);
        }
        // During another reader's turn a poll finds no data.
        if held_by_other {
            return BifRet::ok(
                env.ctx
                    .brand_raw(RawWord::atom(env.atoms.intern("timeout"))),
            );
        }
    }
    if let Some(select_ref) = select_ref {
        let entry = res.requests().enter(kind, pid, select_ref);
        match entry {
            CoreRequestEntry::Proceed => {}
            CoreRequestEntry::Queued => {
                return BifRet::ok(env.ctx.brand_raw(RawWord::atom(env.atoms.intern("select"))));
            }
            CoreRequestEntry::AlreadyQueued => return raise_invalid_state(env),
        }
    }
    let ret = match body(env) {
        RequestBody::Finished(ret) => ret,
        RequestBody::Parked(ret) => return ret,
    };
    finish_request(env, kind, id, &res, select_ref, ret)
}

/// Ends a parked writer's turn once its dirty job has finished with `ret`.
pub(super) fn finish_parked_request<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    kind: CoreRequestKind,
    sock_v: BifVal<'call>,
    ref_v: BifVal<'call>,
    ret: BifRet<'call>,
) -> BifRet<'call> {
    let select_ref = parse_select_ref_id(&env.ctx.heap, ref_v.raw());
    let Some(id) = extract_socket_handle(env.ctx, env.atoms, sock_v.raw()).ok() else {
        return ret;
    };
    match (
        select_ref,
        super::socket_registry_from_env(env).get_socket(id),
    ) {
        (Some(select_ref), Some(res)) => finish_request(env, kind, id, &res, Some(select_ref), ret),
        // Without a handle the operation never joined the queue.
        _ => ret,
    }
}

/// Moves the `kind` queue on after the current requestor's operation ended
/// with `ret`, aborting the waiting requestors when it failed.
fn finish_request<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    kind: CoreRequestKind,
    id: ColdHandleId,
    res: &CoreSocketResource,
    select_ref: Option<u64>,
    ret: BifRet<'call>,
) -> BifRet<'call> {
    let pid = env.self_pid;
    let failure = failure_reason(env, ret);
    // `send_check_fail` keeps the writer and its queue on EINVAL.
    if kind == CoreRequestKind::Writer && failure == Some("einval") {
        return ret;
    }
    let (abort, activated, invalid_waiter) =
        res.update_requests(|requests| requests.finish(kind, pid, select_ref, failure.is_some()));
    let reg = super::socket_registry_from_env(env);
    if activated {
        reg.ensure_reactor();
        reg.wake_reactor();
    }
    if let Some(w) = invalid_waiter {
        reg.emit_notifications(&[CoreSocketNotification::Select {
            target_pid: w.caller_pid,
            sock: id,
            select_ref: w.select_ref,
        }]);
    }
    if let Some(reason) = failure {
        let notes: Vec<CoreSocketNotification> = abort
            .into_iter()
            .map(|w| CoreSocketNotification::Abort {
                target_pid: w.caller_pid,
                sock: id,
                select_ref: w.select_ref,
                reason,
            })
            .collect();
        reg.emit_notifications(&notes);
    }
    ret
}

pub(super) fn raise_invalid_state<'call>(env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    let invalid = RawWord::atom(env.atoms.intern("invalid"));
    let state = RawWord::atom(env.atoms.intern("state"));
    let reason = alloc_tuple2_raw(env.ctx, invalid, state);
    raise_cold_raw(ExcClass::Error, reason)
}

/// The reason of an `{error, Reason}` or `{error, {Reason, Data}}` reply
/// whose reason is an error atom.
fn failure_reason(env: &CoreBifEnv<'_, '_, '_>, ret: BifRet<'_>) -> Option<&'static str> {
    let value = ret.into_result().ok()?.raw();
    let [tag, reason] = read_tuple(&env.ctx.heap, value)? else {
        return None;
    };
    if !atom_eq(env.atoms, *tag, "error") {
        return None;
    }
    let reason = match read_tuple(&env.ctx.heap, *reason) {
        Some([reason, _data]) => *reason,
        _ => *reason,
    };
    let name = atom_name_owned(env.atoms, reason)?;
    crate::net::socket_nif::errno::static_reason(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_writer_turn_outlives_its_owner_until_released() {
        let (owner, next) = (RawWord::small(1), RawWord::small(2));
        let mut requests = CoreRequestQueues::default();
        assert!(matches!(
            requests.enter(CoreRequestKind::Writer, owner, 10),
            CoreRequestEntry::Proceed
        ));
        assert!(matches!(
            requests.enter(CoreRequestKind::Writer, next, 20),
            CoreRequestEntry::Queued
        ));
        requests.hold(CoreRequestKind::Writer, owner);

        // The owner exits while its transfer still runs: the turn stays.
        assert!(requests.drop_pid(owner).is_empty());
        assert!(requests.held_by_other(CoreRequestKind::Writer, next));

        // Once the transfer stops, the next writer gets the turn.
        let ((), activated) = requests.release_held(CoreRequestKind::Writer, owner);
        assert_eq!(
            activated.map(|s| (s.caller_pid, s.select_ref)),
            Some((next, 20))
        );
        assert!(!requests.held_by_other(CoreRequestKind::Writer, next));
    }
}
