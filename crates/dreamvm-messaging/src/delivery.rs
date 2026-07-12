//! [`Delivery<T>`] and [`classify`] -- the OTP envelope unwrapped exactly once.

use dreamvm_bif_traits::{KernelMask, Sig};
use dreamvm_nif::{Decode, TermRef};
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use erly_symbols::{Atom, Pid, Ref};

use crate::kernel::NodeInfo;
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
/// The kernel-event arms (`Signal`/`NodeUp`/`NodeDown`/`PgJoin`/`PgLeave`) are
/// produced by [`classify_with_kernel`] only when the receiving process has
/// armed the matching [`KernelMask`] source (C7,
/// `04-messaging.md`). Pre-1.0, additive variants are deliberately
/// compile-visible to exhaustive matches (the open world is MATCHED, never
/// silently grown), so this enum carries no `#[non_exhaustive]` (ADR 0007; and
/// it would break the Foreign-enforcement-by-exhaustiveness law).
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
    /// An OS signal the process trapped via `env.trap_signal` (the kernel
    /// `{notify, SigAtom}`). Only produced under [`KernelMask::SIGNALS`].
    Signal(Sig),
    /// A monitored node came up (`{nodeup, Node}` / `{nodeup, Node, Info}`).
    /// Only produced under [`KernelMask::NODES`].
    NodeUp {
        /// The node that came up.
        node: Atom,
        /// The decoded topology info (all-`None` for a bare `{nodeup, Node}`).
        info: NodeInfo,
    },
    /// A monitored node went down (`{nodedown, Node}` / `{nodedown, Node,
    /// Info}`). Only produced under [`KernelMask::NODES`].
    NodeDown {
        /// The node that went down.
        node: Atom,
        /// The decoded topology info, including `reason` when present.
        info: NodeInfo,
    },
    /// Members joined a monitored pg group (`{Ref, join, Group, Pids}`). Only
    /// produced under [`KernelMask::PG`].
    PgJoin {
        /// The group (any term; owned off-heap).
        group: OffHeapTerm,
        /// The pids that joined.
        pids: Vec<Pid>,
    },
    /// Members left a monitored pg group (`{Ref, leave, Group, Pids}`). Only
    /// produced under [`KernelMask::PG`].
    PgLeave {
        /// The group (any term; owned off-heap).
        group: OffHeapTerm,
        /// The pids that left.
        pids: Vec<Pid>,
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

/// [`classify`] with kernel-event recognition gated by `mask` (C7,
/// `04-messaging.md` "The kernel is message-shaped").
///
/// When a source's [`KernelMask`] bit is set, the matching wire shape is
/// recognised BEFORE the protocol decode and yields its kernel arm:
///
/// - [`SIGNALS`](KernelMask::SIGNALS): `{notify, SigAtom}` ->
///   [`Signal`](Delivery::Signal).
/// - [`NODES`](KernelMask::NODES): `{nodeup|nodedown, Node[, Info]}` ->
///   [`NodeUp`](Delivery::NodeUp) / [`NodeDown`](Delivery::NodeDown).
/// - [`PG`](KernelMask::PG): `{Ref, join|leave, Group, Pids}` ->
///   [`PgJoin`](Delivery::PgJoin) / [`PgLeave`](Delivery::PgLeave)
///   (`pg.erl` `notify/5`).
///
/// A shape whose source bit is NOT set falls through to [`classify`] unchanged
/// -- so a user protocol carrying a `{nodeup, X}`-shaped `Info` term is only
/// ever misread as a kernel event if the process actually opted into that
/// source. `classify(msg)` is exactly `classify_with_kernel(msg,
/// KernelMask::EMPTY)`.
pub fn classify_with_kernel<T: Decode>(msg: OffHeapTerm, mask: KernelMask) -> Delivery<T> {
    // Kernel arms are decided from a borrow and carry only OWNED values (Sig,
    // detached refs/pids/terms), so a miss leaves `msg` untouched to hand to
    // `classify`, which then MOVEs it into `Foreign` as usual.
    if !mask.is_empty()
        && let Some(kernel) = decide_kernel::<T>(msg.as_term(), mask)
    {
        return kernel;
    }
    classify(msg)
}

/// Recognise a kernel-event wire shape gated by `mask`, or `None` to fall
/// through to [`classify`]. Borrow-only: produces owned/detached values.
fn decide_kernel<T>(term: &Term, mask: KernelMask) -> Option<Delivery<T>> {
    let ReprView::Tuple(elems) = term.view() else {
        return None;
    };

    // Signals: {notify, SigAtom}.
    if mask.contains(KernelMask::SIGNALS)
        && elems.len() == 2
        && tag_name(&elems[0]) == Some("notify")
        && let Some(sig) = elems[1]
            .as_atom()
            .and_then(|a| Sig::from_atom_name(a.atom().as_str()))
    {
        return Some(Delivery::Signal(sig));
    }

    // Node topology: {nodeup|nodedown, Node} or {..., Node, Info}.
    if mask.contains(KernelMask::NODES) && (elems.len() == 2 || elems.len() == 3) {
        let down = match tag_name(&elems[0]) {
            Some("nodeup") => false,
            Some("nodedown") => true,
            _ => return None,
        };
        let node = elems[1].as_atom()?.atom().clone();
        let info = if elems.len() == 3 {
            NodeInfo::decode(&elems[2])
        } else {
            NodeInfo::default()
        };
        return Some(if down {
            Delivery::NodeDown { node, info }
        } else {
            Delivery::NodeUp { node, info }
        });
    }

    // pg membership: {Ref, join|leave, Group, Pids}.
    if mask.contains(KernelMask::PG) && elems.len() == 4 && elems[0].as_reference().is_some() {
        let join = match tag_name(&elems[1]) {
            Some("join") => true,
            Some("leave") => false,
            _ => return None,
        };
        let group = OffHeapTerm::detach(&elems[2]);
        let pids = decode_pid_list(&elems[3])?;
        return Some(if join {
            Delivery::PgJoin { group, pids }
        } else {
            Delivery::PgLeave { group, pids }
        });
    }

    None
}

/// Decode a proper list of pids (`[Pid, ..]`), or `None` if any element is not
/// a pid or the list is improper -- in which case the message is not the pg
/// shape we thought and falls through to [`classify`].
fn decode_pid_list(list: &Term) -> Option<Vec<Pid>> {
    let mut out = Vec::new();
    let mut cur = list;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.as_pid()?.inner().clone());
                cur = tail;
            }
            _ => return None,
        }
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
                    mref: mref.inner().clone(),
                    pid: pid.inner().clone(),
                    reason: OffHeapTerm::detach(&elems[4]),
                },
                _ => info_or_foreign::<T>(term),
            }
        }
        // {'EXIT', Pid, Reason}: a trap_exit link exit.
        (3, Some("EXIT")) => match elems[1].as_pid() {
            Some(pid) => Decision::Exit {
                pid: pid.inner().clone(),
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
