//! Mailbox of an async grain activation: a bounded number of requests, and control messages
//! that a full mailbox never refuses.
//!
//! The activation moves requests from its channel into its reentrancy gate as they arrive, so
//! a channel's own capacity would not bound them. Each request instead takes a slot that it
//! keeps until its turn finishes. Control messages take none. Passivation, merge and handoff
//! requests keep their place among the requests sent before them; an eviction has a channel
//! of its own, which the activation reads first.

use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "beam-core")]
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(feature = "beam-core")]
use std::sync::Mutex;

use dreamvm_core_actor::grain::GrainError;
#[cfg(feature = "beam-core")]
use dreamvm_core_actor::grain::GrainKey;
use tokio::sync::mpsc;

use super::grain_pid::process_exited;
#[cfg(feature = "beam-core")]
use super::lock;
use super::{Delivery, GrainEnvelope, ReplyResponder, abort_envelope};

/// One request's place in an activation's mailbox, freed when the request is done.
#[derive(Debug)]
pub(crate) struct MailSlot(Arc<AtomicUsize>);

impl Drop for MailSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Mail in an activation's queue. A request keeps its slot until its turn finishes.
#[derive(Debug)]
pub(crate) struct QueuedMail {
    pub(crate) env: GrainEnvelope,
    pub(crate) slot: Option<MailSlot>,
}

/// A request to stop an activation without passivating it.
pub(crate) struct Eviction {
    pub(crate) reason: GrainError,
    pub(crate) done: Option<ReplyResponder>,
    pub(crate) cause: EvictionCause,
}

/// Why an activation is evicted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvictionCause {
    /// A caller or the host asked for it.
    Requested,
    /// The process behind the activation's PID exited.
    ProcessExited,
    /// The type of this stateless worker was registered again. A worker that is still
    /// starting stops at once; any other first finishes its running turns.
    Superseded,
}

impl EvictionCause {
    /// Whether requests that have not started go to the next activation.
    pub(crate) fn hands_on(self) -> bool {
        self != Self::Requested
    }
}

impl Eviction {
    /// Answer an eviction of an activation that has already stopped.
    pub(crate) fn confirm(self) {
        if let Some(done) = self.done {
            done.resolve(Ok(Vec::new()));
        }
    }
}

/// Sending half of an activation's mailbox.
#[derive(Clone)]
pub(crate) struct GrainMailbox {
    mail: mpsc::UnboundedSender<QueuedMail>,
    evictions: mpsc::UnboundedSender<Eviction>,
    /// Requests accepted and not yet done.
    queued: Arc<AtomicUsize>,
    capacity: usize,
}

impl GrainMailbox {
    pub(crate) fn is_closed(&self) -> bool {
        self.mail.is_closed()
    }

    /// Send `env`, refusing a request once the activation holds as many as it may.
    pub(crate) fn send(&self, env: GrainEnvelope) -> Delivery {
        if env.is_request() {
            let taken = self
                .queued
                .try_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                    (queued < self.capacity).then_some(queued + 1)
                });
            if taken.is_err() {
                if self.is_closed() {
                    return Err(env);
                }
                let full = GrainError::ActivationQueueFull;
                abort_envelope(env, &full);
                return Ok(Err(full));
            }
            let slot = Some(MailSlot(Arc::clone(&self.queued)));
            return self.push(env, slot).map(Ok);
        }
        match env {
            GrainEnvelope::EvictWithoutPassivate { reason, done } if !self.is_closed() => self
                .evictions
                .send(Eviction {
                    reason,
                    done,
                    cause: EvictionCause::Requested,
                })
                .map(Ok)
                .map_err(|mpsc::error::SendError(Eviction { reason, done, .. })| {
                    GrainEnvelope::EvictWithoutPassivate { reason, done }
                }),
            env => self.push(env, None).map(Ok),
        }
    }

    /// Stops the activation once the process behind its PID exits. It does not keep the
    /// mailbox open.
    pub(crate) fn process_exit_eviction(&self) -> impl FnOnce() + Send + 'static {
        let evictions = self.evictions.clone();
        move || {
            let _ = evictions.send(Eviction {
                reason: process_exited(),
                done: None,
                cause: EvictionCause::ProcessExited,
            });
        }
    }

    /// Retire this stateless worker, whose type was registered again.
    pub(crate) fn supersede(&self) {
        let _ = self.evictions.send(Eviction {
            reason: GrainError::GrainNotFound,
            done: None,
            cause: EvictionCause::Superseded,
        });
    }

    /// [`Self::send`] for mail whose sender waits for an answer: `Err` hands the mail back
    /// because the activation stopped, and a full mailbox has answered it.
    pub(crate) fn deliver(&self, env: GrainEnvelope) -> Result<(), GrainEnvelope> {
        self.send(env).map(drop)
    }

    /// Whether the activation may hold another request.
    #[cfg(feature = "cluster")]
    pub(crate) fn has_room(&self) -> bool {
        self.queued.load(Ordering::Acquire) < self.capacity
    }

    /// Send mail an earlier activation of this grain accepted, even past the limit.
    pub(crate) fn send_accepted(&self, env: GrainEnvelope) -> Result<(), GrainEnvelope> {
        let slot = env.is_request().then(|| {
            self.queued.fetch_add(1, Ordering::AcqRel);
            MailSlot(Arc::clone(&self.queued))
        });
        self.push(env, slot)
    }

    /// Put `queued` mail of this activation back in its mailbox.
    #[cfg(feature = "cluster")]
    pub(crate) fn requeue(&self, queued: QueuedMail) -> Result<(), GrainEnvelope> {
        self.push(queued.env, queued.slot)
    }

    /// A new queue for the same activation, and the mailbox that fills it.
    #[cfg(feature = "cluster")]
    pub(crate) fn reopened(&self) -> (Self, MailQueue) {
        let (mail, rx) = mpsc::unbounded_channel();
        let reopened = Self {
            mail,
            ..self.clone()
        };
        (reopened, MailQueue::new(rx))
    }

    fn push(&self, env: GrainEnvelope, slot: Option<MailSlot>) -> Result<(), GrainEnvelope> {
        self.mail
            .send(QueuedMail { env, slot })
            .map_err(|mpsc::error::SendError(QueuedMail { env, .. })| env)
    }
}

/// Receiving half of an activation's mailbox: mail it held back, then its channel.
#[derive(Debug)]
pub(crate) struct MailQueue {
    held: VecDeque<QueuedMail>,
    rx: mpsc::UnboundedReceiver<QueuedMail>,
}

impl MailQueue {
    fn new(rx: mpsc::UnboundedReceiver<QueuedMail>) -> Self {
        Self {
            held: VecDeque::new(),
            rx,
        }
    }

    /// A queue that is empty and stays empty.
    #[cfg(feature = "cluster")]
    pub(crate) fn ended() -> Self {
        Self::new(mpsc::unbounded_channel().1)
    }

    /// Refuse new mail. Mail already sent can still be received.
    pub(crate) fn close(&mut self) {
        self.rx.close();
    }

    /// Keep `mail`, which arrived after everything held so far, for later.
    pub(crate) fn hold(&mut self, mail: QueuedMail) {
        self.held.push_back(mail);
    }

    /// Put back `mail`, taken from the front of the queue.
    pub(crate) fn put_back(&mut self, mail: Vec<QueuedMail>) {
        for mail in mail.into_iter().rev() {
            self.held.push_front(mail);
        }
    }

    #[cfg(feature = "cluster")]
    pub(crate) fn len(&self) -> usize {
        self.held.len() + self.rx.len()
    }

    pub(crate) fn try_next(&mut self) -> Option<QueuedMail> {
        self.held.pop_front().or_else(|| self.rx.try_recv().ok())
    }

    /// The next mail, or `None` once every sender is gone or the closed queue is empty.
    pub(crate) async fn next(&mut self) -> Option<QueuedMail> {
        match self.held.pop_front() {
            Some(mail) => Some(mail),
            None => self.rx.recv().await,
        }
    }

    /// The next mail to arrive, leaving held mail where it is.
    pub(crate) async fn next_arrival(&mut self) -> Option<QueuedMail> {
        self.rx.recv().await
    }
}

/// Construct the mailbox of an activation holding at most `max_queued` requests, with the
/// queue of its mail and the channel of its evictions.
pub(crate) fn grain_mailbox(
    max_queued: usize,
) -> (GrainMailbox, MailQueue, mpsc::UnboundedReceiver<Eviction>) {
    let (mail, rx) = mpsc::unbounded_channel();
    let (evictions, evict_rx) = mpsc::unbounded_channel();
    let mailbox = GrainMailbox {
        mail,
        evictions,
        queued: Arc::default(),
        capacity: max_queued.max(1),
    };
    (mailbox, MailQueue::new(rx), evict_rx)
}

/// Counts, per grain, the casts accepted for a grain that is not running yet and on their way
/// to it.
#[cfg(feature = "beam-core")]
#[derive(Clone, Default)]
pub(crate) struct StartingCasts(Arc<Mutex<HashMap<GrainKey, usize>>>);

/// One cast's place in [`StartingCasts`], freed when the cast is in its grain's queue or lost.
#[cfg(feature = "beam-core")]
pub(crate) struct StartingCast {
    casts: StartingCasts,
    key: GrainKey,
}

#[cfg(feature = "beam-core")]
impl StartingCasts {
    /// Take a place for a cast to `key`, which may have `max_queued` of them.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::ActivationQueueFull`] if all are taken.
    pub(crate) fn take_place(
        &self,
        key: &GrainKey,
        max_queued: usize,
    ) -> Result<StartingCast, GrainError> {
        let mut starting = lock(&self.0);
        let taken = starting.get(key).copied().unwrap_or(0);
        if taken >= max_queued.max(1) {
            return Err(GrainError::ActivationQueueFull);
        }
        starting.insert(key.clone(), taken + 1);
        drop(starting);
        Ok(StartingCast {
            casts: self.clone(),
            key: key.clone(),
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.0).is_empty()
    }
}

#[cfg(feature = "beam-core")]
impl Drop for StartingCast {
    fn drop(&mut self) {
        let mut starting = lock(&self.casts.0);
        if let Some(taken) = starting.get_mut(&self.key) {
            *taken -= 1;
            if *taken == 0 {
                starting.remove(&self.key);
            }
        }
    }
}
