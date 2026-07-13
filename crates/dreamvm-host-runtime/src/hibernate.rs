//! Idle-state compaction for hosted Rust services.
//!
//! Native process messages live off heap, so BEAM heap compaction has little to
//! reclaim. A native service instead hibernates by replacing its working Rust
//! state with a cheaper dormant form. The next message resumes the working
//! state before callbacks continue.
//!
//! [`HibernateAfter`] applies only while the service waits indefinitely. An
//! active receive timeout suppresses idle hibernation, matching OTP's
//! `hibernate_after` behavior. Callback-requested hibernation is not yet
//! available because `erly_genserver_core::Timeout` has no `Hibernate` action.

use erly_genserver_core::GenServer;

/// A [`GenServer`] that can shed its working state while idle.
///
/// The dormant state must be `Send` so the runtime can hold it while the process
/// is parked. It does not need to implement DREAM's term conversion traits.
///
/// # The author's obligation
///
/// [`Self::hibernate`] runs between messages. Its implementation should release
/// caches, buffers, connections, or other state which can be rebuilt later. A
/// dormant value that retains the whole working state provides no memory
/// benefit.
///
/// # Failure
///
/// A failed [`Self::resume`] exits the service through its ordinary supervised
/// exit path with the returned reason.
pub trait Hibernate: GenServer {
    /// The dormant form: what the process holds while asleep.
    type Dormant: Send + 'static;

    /// Trade the working state for the dormant one. The working state is
    /// consumed, so its allocations are freed the moment this returns.
    fn hibernate(state: Self::State) -> Self::Dormant;

    /// Rebuild the working state. `Err(Reason)` exits the process with `Reason`.
    fn resume(dormant: Self::Dormant) -> Result<Self::State, erly_etf::Term>;
}

/// How long a service may sit idle before it hibernates.
///
/// This is the native-service equivalent of OTP's `hibernate_after` option.
/// The default is [`Never`](Self::Never); hibernation is useful when reclaiming
/// the working state outweighs rebuilding it after the next message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HibernateAfter {
    /// Never hibernate (OTP's default; the `infinity` loop has no `after`).
    Never,
    /// Hibernate after this many milliseconds of idleness.
    Millis(u64),
}

impl HibernateAfter {
    /// The idle deadline, or `None` when hibernation is off.
    pub(crate) fn deadline(self) -> Option<std::time::Duration> {
        match self {
            Self::Never => None,
            Self::Millis(ms) => Some(std::time::Duration::from_millis(ms)),
        }
    }
}
