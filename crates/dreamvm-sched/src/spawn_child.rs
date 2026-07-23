//! Scheduler-owned child spawning for Rust hosts.
//!
//! Rust tasks cannot mutate a scheduler's process table directly. They submit a
//! factory through [`SpawnChildRequest`] and await its result instead. A
//! successful request returns a [`SpawnChildLease`], not a bare pid. The lease
//! keeps cleanup ownership until the caller has finished initialization and
//! explicitly claims the child.

use erly_symbols::Pid as ErlPid;

use crate::Scheduler;

/// A child factory run once on the scheduler thread.
pub type SpawnChildFactory =
    Box<dyn FnOnce(&mut Scheduler) -> Result<ErlPid, ChildSpawnError> + Send>;

/// A typed failure returned by a child factory.
pub type ChildSpawnError = Box<dyn std::error::Error + Send + Sync>;

/// A child factory panicked while running on the scheduler thread.
///
/// The scheduler catches the unwind so one native child cannot take down the
/// VM. Higher runtime layers map this typed failure into their public spawn
/// error without asking callers to parse a diagnostic string.
#[derive(Debug)]
pub struct ChildFactoryPanic {
    message: String,
}

impl ChildFactoryPanic {
    pub(crate) fn new(message: String) -> Self {
        Self { message }
    }

    /// The bounded panic payload captured at the scheduler boundary.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ChildFactoryPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "child factory panicked: {}", self.message)
    }
}

impl std::error::Error for ChildFactoryPanic {}

/// Result delivered for a scheduler-owned child spawn.
pub type SpawnChildResult = Result<SpawnChildLease, ChildSpawnError>;

pub(crate) enum SpawnChildReply {
    Async(tokio::sync::oneshot::Sender<SpawnChildResult>),
    Blocking(std::sync::mpsc::Sender<SpawnChildResult>),
}

impl SpawnChildReply {
    pub(crate) fn send(self, result: SpawnChildResult) {
        match self {
            Self::Async(reply) => {
                let _ = reply.send(result);
            }
            Self::Blocking(reply) => {
                let _ = reply.send(result);
            }
        }
    }
}

pub(crate) enum SpawnChildRequestKind {
    Spawn {
        factory: SpawnChildFactory,
        reply: SpawnChildReply,
    },
    Reap {
        pid: ErlPid,
    },
}

/// A scheduler request to create or reap a native child process.
///
/// Use [`Self::new_async`] from an async caller and [`Self::new_blocking`] from
/// an explicitly blocking API. Successful spawn replies carry a
/// [`SpawnChildLease`], which must be held through the child's initialization
/// handshake.
pub struct SpawnChildRequest(SpawnChildRequestKind);

impl SpawnChildRequest {
    /// Build a request whose reply can be awaited without blocking a Tokio
    /// worker.
    pub fn new_async(
        factory: SpawnChildFactory,
    ) -> (Self, tokio::sync::oneshot::Receiver<SpawnChildResult>) {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        (
            Self(SpawnChildRequestKind::Spawn {
                factory,
                reply: SpawnChildReply::Async(reply),
            }),
            receiver,
        )
    }

    /// Build a request for an explicitly blocking caller.
    pub fn new_blocking(
        factory: SpawnChildFactory,
    ) -> (Self, std::sync::mpsc::Receiver<SpawnChildResult>) {
        let (reply, receiver) = std::sync::mpsc::channel();
        (
            Self(SpawnChildRequestKind::Spawn {
                factory,
                reply: SpawnChildReply::Blocking(reply),
            }),
            receiver,
        )
    }

    pub(crate) fn into_kind(self) -> SpawnChildRequestKind {
        self.0
    }

    pub(crate) fn reap(pid: ErlPid) -> Self {
        Self(SpawnChildRequestKind::Reap { pid })
    }
}

/// Temporary ownership of a child created by the scheduler.
///
/// Dropping an unclaimed lease asks the same VM to reap the child. This covers
/// cancellation before the reply is observed as well as cancellation during a
/// later initialization handshake.
#[derive(Debug)]
pub struct SpawnChildLease {
    pid: Option<ErlPid>,
    cleanup: std::sync::mpsc::Sender<SpawnChildRequest>,
}

impl SpawnChildLease {
    pub(crate) fn new(pid: ErlPid, cleanup: std::sync::mpsc::Sender<SpawnChildRequest>) -> Self {
        Self {
            pid: Some(pid),
            cleanup,
        }
    }

    /// Borrow the child pid while the lease still owns cleanup.
    ///
    /// # Panics
    ///
    /// Panics if the lease has already been claimed via [`Self::claim`].
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.pid
            .as_ref()
            .expect("a claimed spawn lease cannot be inspected")
    }

    /// Transfer ownership to the caller and disarm automatic cleanup.
    ///
    /// # Panics
    ///
    /// Panics if called more than once on the same lease.
    #[must_use]
    pub fn claim(mut self) -> ErlPid {
        self.pid
            .take()
            .expect("a spawn lease can only be claimed once")
    }
}

impl Drop for SpawnChildLease {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            let _ = self.cleanup.send(SpawnChildRequest::reap(pid));
        }
    }
}
