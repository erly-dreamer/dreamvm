//! [`Delivery<T>`] and [`classify`] -- the OTP envelope unwrapped exactly once.

use dreamvm_nif::{Decode, TermRef};
use dreamvm_term::{OffHeapTerm, Pid, Ref, ReprView, Term};

use crate::reply::ReplyTo;

/// A received message, with its OTP envelope unwrapped exactly once.
///
/// OWNED: a `Delivery` borrows NOTHING from the fiber or its `Env` -- the
/// term-bearing arms ([`Foreign`](Delivery::Foreign), and the `Down`/`Exit`
/// reasons) hold detached [`OffHeapTerm`] backings. This is the owned-delivery
/// invariant the suspend borrow law rests on (`03-env-and-suspend.md`).
///
/// [`Foreign`](Delivery::Foreign) is a variant of the enum ITSELF, so an
/// exhaustive match cannot skip the open world -- a term that decoded as none
/// of your protocol lands there with its bytes intact. The protocol enum `T`
/// therefore carries NO catch-all variant (adding one would double-model the
/// open world).
///
/// C7 adds `Signal`/`NodeUp`/`NodeDown`/`PgJoin`/`PgLeave` later. Pre-1.0,
/// additive variants are deliberately compile-visible to exhaustive matches
/// (the open world is MATCHED, never silently grown), so this enum carries no
/// `#[non_exhaustive]` (ADR 0007; and it would break the
/// Foreign-enforcement-by-exhaustiveness law).
pub enum Delivery<T> {
    /// A `{'$gen_call', {FromPid, Tag}, Msg}` -- a synchronous request. `msg`
    /// is the decoded protocol value; `from` is the typed reply capability.
    Call {
        /// The decoded request payload.
        msg: T,
        /// The typed reply capability (answer with [`ReplyTo::reply`]).
        from: ReplyTo,
    },
    /// A `{'$gen_cast', Msg}` -- a fire-and-forget request.
    Cast(T),
    /// A plain message that decoded as your protocol `T` but carried no OTP
    /// envelope.
    Info(T),
    /// A `{'DOWN', Ref, process, Pid, Reason}` monitor down.
    Down {
        /// The monitor ref that fired.
        mref: Ref,
        /// The pid that went down.
        pid: Pid,
        /// The exit reason (owned, detached off-heap).
        reason: OffHeapTerm,
    },
    /// A `{'EXIT', Pid, Reason}` link exit (delivered to a `trap_exit` process).
    Exit {
        /// The pid that exited.
        pid: Pid,
        /// The exit reason (owned, detached off-heap).
        reason: OffHeapTerm,
    },
    /// The open world: a term that decoded as none of your protocol, its
    /// ORIGINAL bytes intact (never partially consumed).
    Foreign(OffHeapTerm),
}

impl<T> Delivery<T> {
    /// FALLIBLE borrow of the raw backing. Only the term-bearing arm
    /// ([`Foreign`](Delivery::Foreign)) carries one -- `Down`/`Exit` reasons are
    /// already owned typed slots, and the decoded arms hold `T`, not a term.
    ///
    /// `Option`, not `Result` (a landed-shape refinement of `03`'s "fallible"
    /// wording): there is no error to report, just arms with no raw backing.
    /// The prototyped-and-rejected alternative (per-variant `Msg<T>` wrappers)
    /// is documented in `03`; do not resurrect it.
    #[inline]
    pub fn borrow(&self) -> Option<TermRef<'_>> {
        match self {
            Delivery::Foreign(t) => Some(TermRef::new(t.as_term())),
            _ => None,
        }
    }
}

/// THE envelope unwrap, exactly once. Used by every native receiver (fiber
/// recv, in-scheduler specialist, test facade). NOT used by the erly
/// `GenServer` core, which owns its own service-side classify -- they coexist
/// by design (`04-messaging.md`).
///
/// Recognised envelopes:
///
/// - `{'$gen_call', {FromPid, Tag}, Msg}` -> [`Call`](Delivery::Call). `Tag` is
///   EITHER a plain `reference()` OR the OTP-24+ `[alias | Ref]` improper list
///   (`gen.erl` `do_call/4`, lines 239-268; the alias form is what a modern
///   `GenServer.call` emits). A `Call` whose inner `Msg` fails to decode
///   becomes [`Foreign`](Delivery::Foreign) with the whole original term and
///   the `ReplyTo` NOT extracted -- an un-replied foreign call times out
///   caller-side, BEAM-faithfully.
/// - `{'$gen_cast', Msg}` -> [`Cast`](Delivery::Cast).
/// - `{'DOWN', Ref, process, Pid, Reason}` -> [`Down`](Delivery::Down).
/// - `{'EXIT', Pid, Reason}` -> [`Exit`](Delivery::Exit).
/// - anything else: `Msg` decodes as `T` -> [`Info`](Delivery::Info); a decode
///   miss -> [`Foreign`](Delivery::Foreign) with the original bytes intact.
pub fn classify<T: Decode>(msg: OffHeapTerm) -> Delivery<T> {
    // Decide from a borrow of the term, producing only OWNED values (T, the
    // ref/pid/reason detaches, the ReplyTo) so the decision holds no borrow of
    // `msg` -- which lets the `Foreign` arm MOVE `msg` in without a borrow
    // conflict (the reason `classify` is split this way).
    match decide::<T>(msg.as_term()) {
        Decision::Call { msg: m, from } => Delivery::Call { msg: m, from },
        Decision::Cast(m) => Delivery::Cast(m),
        Decision::Info(m) => Delivery::Info(m),
        Decision::Down { mref, pid, reason } => Delivery::Down { mref, pid, reason },
        Decision::Exit { pid, reason } => Delivery::Exit { pid, reason },
        Decision::Foreign => Delivery::Foreign(msg),
    }
}

/// The borrow-free classification decision (see [`classify`]).
enum Decision<T> {
    Call {
        msg: T,
        from: ReplyTo,
    },
    Cast(T),
    Info(T),
    Down {
        mref: Ref,
        pid: Pid,
        reason: OffHeapTerm,
    },
    Exit {
        pid: Pid,
        reason: OffHeapTerm,
    },
    Foreign,
}

fn decide<T: Decode>(term: &Term) -> Decision<T> {
    let ReprView::Tuple(elems) = term.view() else {
        return info_or_foreign::<T>(term);
    };
    match (elems.len(), tag_name(&elems[0])) {
        (3, Some("$gen_call")) => match ReplyTo::from_wire(&elems[1]) {
            // A well-formed `{FromPid, Tag}` From: decode the inner Msg.
            Some(from) => match T::decode(TermRef::new(&elems[2])) {
                Ok(m) => Decision::Call { msg: m, from },
                // Inner decode miss: the WHOLE term is foreign and the ReplyTo
                // is NOT extracted (BEAM-faithful un-replied call).
                Err(_) => Decision::Foreign,
            },
            // Malformed From tuple: not a call we can answer.
            None => Decision::Foreign,
        },
        (2, Some("$gen_cast")) => match T::decode(TermRef::new(&elems[1])) {
            Ok(m) => Decision::Cast(m),
            Err(_) => Decision::Foreign,
        },
        // {'DOWN', Ref, process, Pid, Reason}: process monitors only (a port
        // DOWN is not a v0.8 Delivery arm; it falls through to Info/Foreign).
        (5, Some("DOWN")) if tag_name(&elems[2]) == Some("process") => {
            match (elems[1].as_reference(), elems[3].as_pid()) {
                (Some(mref), Some(pid)) => Decision::Down {
                    mref: mref.clone(),
                    pid: pid.clone(),
                    reason: OffHeapTerm::detach(&elems[4]),
                },
                _ => info_or_foreign::<T>(term),
            }
        }
        // {'EXIT', Pid, Reason}: a trap_exit link exit.
        (3, Some("EXIT")) => match elems[1].as_pid() {
            Some(pid) => Decision::Exit {
                pid: pid.clone(),
                reason: OffHeapTerm::detach(&elems[2]),
            },
            None => info_or_foreign::<T>(term),
        },
        _ => info_or_foreign::<T>(term),
    }
}

/// A term carrying no recognised OTP envelope: decode it as the protocol `T`
/// (-> `Info`), or fall to the open world (-> `Foreign`).
#[inline]
fn info_or_foreign<T: Decode>(term: &Term) -> Decision<T> {
    match T::decode(TermRef::new(term)) {
        Ok(m) => Decision::Info(m),
        Err(_) => Decision::Foreign,
    }
}

/// The atom NAME of a term, by string content (no atom-table interaction), or
/// `None` if it is not an atom. The `'$gen_call'` / `DOWN` / ... tags are
/// compared through this.
#[inline]
fn tag_name(t: &Term) -> Option<&str> {
    t.as_atom().map(|a| a.atom().as_str())
}
