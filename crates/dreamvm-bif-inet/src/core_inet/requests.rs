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
    /// The current request ended; the turn passed to the returned select.
    Current(Option<CorePendingSelect>),
}

/// What follows an operation's return.
#[derive(Default)]
pub(super) struct CoreRequestFinish {
    pub activate: Option<CorePendingSelect>,
    pub abort: Vec<CorePendingSelect>,
}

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

    /// Ends `pid`'s call: it keeps the turn if it armed a select; otherwise
    /// the turn passes on, or on `failed` every waiting requestor is aborted.
    pub(super) fn finish(
        &mut self,
        kind: CoreRequestKind,
        pid: RawWord,
        select_ref: u64,
        failed: bool,
    ) -> CoreRequestFinish {
        let queue = self.queue(kind);
        let holds = queue
            .current
            .is_some_and(|c| c.pid == pid && c.select_ref == select_ref);
        if !holds || queue.armed {
            return CoreRequestFinish::default();
        }
        if failed {
            queue.current = None;
            let abort = queue
                .waiting
                .drain(..)
                .map(|w| CorePendingSelect {
                    caller_pid: w.pid,
                    interest: kind.interest(),
                    select_ref: w.select_ref,
                })
                .collect();
            return CoreRequestFinish {
                activate: None,
                abort,
            };
        }
        CoreRequestFinish {
            activate: queue.activate_next(kind),
            abort: Vec::new(),
        }
    }

    pub(super) fn cancel(&mut self, select_ref: u64) -> CoreRequestCancel {
        for (kind, queue) in self.queues() {
            if queue.current.is_some_and(|c| c.select_ref == select_ref) {
                return CoreRequestCancel::Current(queue.activate_next(kind));
            }
            if let Some(at) = queue
                .waiting
                .iter()
                .position(|w| w.select_ref == select_ref)
            {
                queue.waiting.remove(at);
                return CoreRequestCancel::Unqueued;
            }
        }
        CoreRequestCancel::NotFound
    }

    /// Forgets a dead process, passing on any turn it held.
    pub(super) fn drop_pid(&mut self, pid: RawWord) -> Vec<CorePendingSelect> {
        let mut activate = Vec::new();
        for (kind, queue) in self.queues() {
            queue.waiting.retain(|w| w.pid != pid);
            if queue.current.is_some_and(|c| c.pid == pid) {
                activate.extend(queue.activate_next(kind));
            }
        }
        activate
    }

    /// Empties every queue on close, returning each requestor to abort.
    pub(super) fn take_all(&mut self) -> Vec<CorePendingSelect> {
        let mut all = Vec::new();
        for (kind, queue) in self.queues() {
            let current = queue.current.take();
            queue.armed = false;
            for r in current.into_iter().chain(queue.waiting.drain(..)) {
                all.push(CorePendingSelect {
                    caller_pid: r.pid,
                    interest: kind.interest(),
                    select_ref: r.select_ref,
                });
            }
        }
        all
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
    let Ok((id, res)) = resolve_socket_resource(env.ctx, env.atoms, sock_v.raw()) else {
        return body(env);
    };
    let pid = env.self_pid;
    let Some(select_ref) = parse_select_ref_id(&env.ctx.heap, ref_v.raw()) else {
        // A `zero` poll during another reader's turn finds no data.
        if kind == CoreRequestKind::Reader
            && atom_eq(env.atoms, ref_v.raw(), "zero")
            && res.requests().held_by_other(kind, pid)
        {
            return BifRet::ok(
                env.ctx
                    .brand_raw(RawWord::atom(env.atoms.intern("timeout"))),
            );
        }
        return body(env);
    };
    let entry = res.requests().enter(kind, pid, select_ref);
    match entry {
        CoreRequestEntry::Proceed => {}
        CoreRequestEntry::Queued => {
            return BifRet::ok(env.ctx.brand_raw(RawWord::atom(env.atoms.intern("select"))));
        }
        CoreRequestEntry::AlreadyQueued => {
            let invalid = RawWord::atom(env.atoms.intern("invalid"));
            let state = RawWord::atom(env.atoms.intern("state"));
            let reason = alloc_tuple2_raw(env.ctx, invalid, state);
            return raise_cold_raw(ExcClass::Error, reason);
        }
    }
    let ret = body(env);
    let failure = failure_reason(env, ret);
    let finish = res
        .requests()
        .finish(kind, pid, select_ref, failure.is_some());
    let reg = current_core_socket_registry();
    if let Some(next) = finish.activate {
        res.register_select(next);
        reg.ensure_reactor();
        reg.wake_reactor();
    }
    if let Some(reason) = failure {
        let notes: Vec<CoreSocketNotification> = finish
            .abort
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

/// The reason of an `{error, Reason}` reply whose reason is an error atom.
fn failure_reason(env: &CoreBifEnv<'_, '_, '_>, ret: BifRet<'_>) -> Option<&'static str> {
    let value = ret.into_result().ok()?.raw();
    let [tag, reason] = read_tuple(&env.ctx.heap, value)? else {
        return None;
    };
    if !atom_eq(env.atoms, *tag, "error") {
        return None;
    }
    let name = atom_name_owned(env.atoms, *reason)?;
    crate::socket_nif::errno::static_reason(&name)
}
