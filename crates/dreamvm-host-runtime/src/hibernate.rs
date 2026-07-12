//! Hibernation for the service tier (v0.8 F1, `docs/rust-interop/05-lifecycle.md`).
//!
//! # What hibernation MEANS for a native process
//!
//! The BEAM law is `erlang:hibernate/{0,3}` -> `erts_hibernate`
//! (`beam_common.c:1568`): full-sweep the process heap down to its live set,
//! discard what the continuation does not need, and become message-driven,
//! resuming from a small saved continuation when a message arrives. It exists to
//! make an idle process cheap.
//!
//! Applied to a native process, that law splits cleanly in two, and only one
//! half is left:
//!
//! - **The BEAM half is a no-op, and that is now a fact, not a hope.** A native
//!   process's messages are `off_heap` (forced at `spawn_rust_process`), so its
//!   BEAM-side heap holds nothing to sweep -- measurably, exactly zero cells, no
//!   matter how much traffic it consumes. There is no BEAM-side reclaim to
//!   perform because there is no BEAM-side memory to reclaim.
//! - **The Rust half is the whole of it.** What an idle native service holds is
//!   its Rust state: the caches, the buffers, the decoded working set. THAT is
//!   what hibernation must shed, and nothing in the BEAM's own hibernate reaches
//!   it.
//!
//! So a native hibernate is: at a quiescent point, trade the fat working state
//! for a thin dormant one, drop the fat one (Rust frees its allocations), and
//! park. On the next message, rebuild the working state from the dormant one and
//! carry on. Same shape as BEAM's, one level down.
//!
//! # The contract
//!
//! [`Hibernate`] is opt-in and additive: a [`GenServer`] that does not implement
//! it never hibernates and pays nothing. A pure-BEAM observer sees no difference
//! either way -- the pid stays alive, the mailbox keeps working, `process_info`
//! answers the same fields, and the next message is served. That is the whole
//! BEAM-compatibility surface of this feature: it adds no observable state a
//! C BEAM observer could be surprised by.
//!
//! # When it fires
//!
//! [`HibernateAfter`] is OTP's `hibernate_after` option, kept faithfully:
//! `gen_server`'s loop hibernates after `HibernateAfter` milliseconds of
//! idleness (`gen_server.erl:2320-2325` -- the `after` clause on the `infinity`
//! loop), and -- this is the part worth being precise about -- **only on the
//! `infinity` loop**. A server with a receive-timeout armed is not idle; it is
//! waiting for a deadline it asked for, and OTP's `hibernate_after` clause is
//! simply not on that code path. The drive loop honours that: an armed
//! [`TimeoutTimer`] suppresses the idle hibernate.
//!
//! The other OTP spelling -- the `hibernate` ACTION returned from a callback
//! (`{noreply, State, hibernate}`) -- is not reachable from here, and the reason
//! is structural rather than a preference: the action rides the same slot as the
//! receive-timeout in OTP's return tuple, whose Rust home is
//! `erly_genserver_core::Timeout`. That enum lives in erly, is shared by every
//! erly substrate (not just DREAM), and gaining a `Hibernate` variant is erly's
//! call to make, not this crate's. Recorded in `05-lifecycle.md` as the one
//! named follow-up rather than worked around with a DREAM-only side channel.

use erly_genserver_core::GenServer;

/// A [`GenServer`] that can shed its working state while idle.
///
/// The state type's bound is the contract: `Send` so the runtime can hold it
/// across the park (and, at the handoff rungs, move it). `Encode + Decode` is
/// deliberately NOT required here -- it is what the cross-node rung will need,
/// and requiring it now would tax the RAM-reclaim rung for a capability it does
/// not use. See `05-lifecycle.md` for where the bounds tighten.
///
/// # The author's obligation
///
/// [`Self::hibernate`] runs at a quiescent point (between messages), so it is
/// the author's job to make the dormant form genuinely cheaper -- dropping a
/// cache, closing a pooled connection, releasing a decoded buffer. A `Dormant`
/// that simply holds the same `State` compiles, hibernates, and reclaims exactly
/// nothing. That is the same obligation `erlang:hibernate` has always placed on
/// BEAM code, and it is equally unenforceable by the runtime.
///
/// # Failure
///
/// [`Self::resume`] returns `Result` because rebuilding a working set can fail
/// (the connection it re-opens may be gone). A failed resume exits the process
/// with the returned reason through the ordinary exit path, so its supervisor
/// restarts it -- let-it-crash, not a wedged server holding an unusable dormant
/// state.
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
/// OTP's `hibernate_after` option (`gen.erl`'s `hibernate_after` /
/// `gen_server.erl:2324`), with OTP's own default: `Never`. Hibernation costs a
/// `hibernate` + `resume` round trip on the next message, so a server that is
/// idle only briefly pays for sleep it does not get to enjoy -- which is exactly
/// why OTP makes it opt-in per server rather than a global policy.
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
