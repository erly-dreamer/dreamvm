//! Decode received terms into typed mailbox deliveries.

use dreamvm_bif_traits::{KernelMask, Sig};
use dreamvm_nif::{Decode, OwnedTerm, TermRef};
use dreamvm_term::{Pid, Ref, ReprView, Term};
use erly_symbols::{Atom, NodeName};

use crate::kernel::NodeInfo;
use crate::reply::{ReplyScope, ReplyTo};

/// The object reported by an OTP process monitor's `DOWN` message.
///
/// A monitor created from a pid reports that pid. A monitor created from a
/// registered-name target reports the original `{Name, Node}` pair, even if
/// the name was later unregistered or rebound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownObject {
    /// A process monitored directly by pid.
    Pid(Pid),
    /// A registered process name monitored on a specific node.
    NameOnNode {
        /// The registered name from the original monitor target.
        name: Atom,
        /// The node from the original monitor target.
        node: NodeName,
    },
}

/// A received message after classifying its OTP envelope.
///
/// The term-bearing variants own detached [`OwnedTerm`] values. A delivery
/// may therefore live across a cooperative suspension without borrowing from a
/// process heap. [`Foreign`](Delivery::Foreign) preserves any message that did
/// not decode as `T`, so protocol enums do not need their own catch-all variant.
///
/// [`classify`] produces the call, cast, info, down, exit, and foreign
/// variants, plus the signal, node, and pg variants for each source enabled in
/// its [`KernelMask`].
#[derive(Debug)]
pub enum Delivery<T> {
    /// A `{'$gen_call', {FromPid, Tag}, Msg}`: a synchronous request. `msg`
    /// is the decoded protocol value; `from` is the typed reply capability.
    Call {
        /// The decoded request payload.
        msg: T,
        /// The typed reply capability. Answer through the receiving process
        /// context, or move it into detached work and use the VM's `Node`
        /// handle. [`ReplyTo::reply_in_env`] is only for an unscoped envelope
        /// parsed inside an in-scheduler native call.
        from: ReplyTo,
    },
    /// A `{'$gen_cast', Msg}`: a fire-and-forget request.
    Cast(T),
    /// A plain message that decoded as your protocol `T` but carried no OTP
    /// envelope.
    Info(T),
    /// A `{'DOWN', Ref, process, Object, Reason}` monitor down.
    Down {
        /// The monitor ref that fired.
        mref: Ref,
        /// The original monitor object: a pid or registered `{Name, Node}`.
        object: DownObject,
        /// The complete exit reason.
        reason: OwnedTerm,
    },
    /// A `{'EXIT', Pid, Reason}` link exit (delivered to a `trap_exit` process).
    Exit {
        /// The pid that exited.
        pid: Pid,
        /// The complete exit reason.
        reason: OwnedTerm,
    },
    /// An OS signal the process trapped via `env.trap_signal` (the kernel
    /// `{notify, SigAtom}`). Only produced under [`KernelMask::SIGNALS`].
    Signal(Sig),
    /// A monitored node came up (`{nodeup, Node}` / `{nodeup, Node, Info}`).
    /// Only produced under [`KernelMask::NODES`].
    NodeUp {
        /// The node that came up.
        node: NodeName,
        /// The decoded topology info (all-`None` for a bare `{nodeup, Node}`).
        info: NodeInfo,
    },
    /// A monitored node went down (`{nodedown, Node}` / `{nodedown, Node,
    /// Info}`). Only produced under [`KernelMask::NODES`].
    NodeDown {
        /// The node that went down.
        node: NodeName,
        /// The decoded topology info, including `reason` when present.
        info: NodeInfo,
    },
    /// Members joined a monitored pg group (`{Ref, join, Group, Pids}`). Only
    /// produced under [`KernelMask::PG`].
    PgJoin {
        /// The subscription ref returned by `pg:monitor/2`.
        subscription: Ref,
        /// The group, which may be any BEAM value.
        group: OwnedTerm,
        /// The pids that joined.
        pids: Vec<Pid>,
    },
    /// Members left a monitored pg group (`{Ref, leave, Group, Pids}`). Only
    /// produced under [`KernelMask::PG`].
    PgLeave {
        /// The subscription ref returned by `pg:monitor/2`.
        subscription: Ref,
        /// The group, which may be any BEAM value.
        group: OwnedTerm,
        /// The pids that left.
        pids: Vec<Pid>,
    },
    /// A term that matched neither an OTP envelope nor your protocol. The
    /// complete original term is retained.
    Foreign(OwnedTerm),
}

impl<T> Delivery<T> {
    /// Borrow the raw term held by [`Delivery::Foreign`].
    ///
    /// Other variants return `None`: decoded messages contain `T`, while down
    /// and exit reasons are exposed through their own fields.
    #[inline]
    pub fn as_foreign_term(&self) -> Option<TermRef<'_>> {
        match self {
            Delivery::Foreign(t) => Some(t.borrow()),
            _ => None,
        }
    }
}

/// Classify one owned mailbox term, recognizing the kernel sources enabled by
/// `mask`.
///
/// Recognised envelopes:
///
/// - `{'$gen_call', {FromPid, Tag}, Msg}` becomes
///   [`Call`](Delivery::Call). `Tag` may be a plain reference, `[alias | Ref]`,
///   or the nested alias tag used by `gen_server:multi_call/4`. If `Msg` does
///   not decode as `T`, the complete envelope becomes
///   [`Foreign`](Delivery::Foreign) and no reply capability is extracted.
/// - `{'$gen_cast', Msg}` -> [`Cast`](Delivery::Cast).
/// - `{'DOWN', Ref, process, Pid | {Name, Node}, Reason}` ->
///   [`Down`](Delivery::Down).
/// - `{'EXIT', Pid, Reason}` -> [`Exit`](Delivery::Exit).
/// - anything else: `Msg` decodes as `T` -> [`Info`](Delivery::Info); a decode
///   miss -> [`Foreign`](Delivery::Foreign) with the complete original term.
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
/// A shape whose source bit is not set falls through to the protocol decode
/// unchanged. A user protocol may therefore use a kernel-like tuple without it
/// becoming a kernel event unless the process subscribed to that source. Pass
/// [`KernelMask::EMPTY`] when the receiver subscribed to no kernel source; the
/// mask is an explicit parameter so a receive path cannot silently drop the
/// kernel events its process subscribed to.
pub fn classify<T: Decode>(msg: OwnedTerm, mask: KernelMask) -> Delivery<T> {
    // Kernel decisions carry only owned values. A miss leaves `msg` untouched
    // for the ordinary classifier.
    if !mask.is_empty()
        && let Some(kernel) = decide_kernel::<T>(msg.borrow().raw(), mask)
    {
        return kernel;
    }
    // Decide from a borrow, but produce only owned values. That lets the
    // `Foreign` arm retain `msg` without a borrow conflict.
    match decide::<T>(msg.borrow().raw()) {
        Decision::Call { msg: m, from } => Delivery::Call { msg: m, from },
        Decision::Cast(m) => Delivery::Cast(m),
        Decision::Info(m) => Delivery::Info(m),
        Decision::Down {
            mref,
            object,
            reason,
        } => Delivery::Down {
            mref,
            object,
            reason,
        },
        Decision::Exit { pid, reason } => Delivery::Exit { pid, reason },
        Decision::Foreign => Delivery::Foreign(msg),
    }
}

/// Classify a process-home delivery and bind any reply capability to its VM.
///
/// Runtime process contexts use this form. Raw protocol inspection should use
/// [`classify`] instead.
#[doc(hidden)]
pub fn classify_scoped<T: Decode>(
    msg: OwnedTerm,
    mask: KernelMask,
    scope: &ReplyScope,
) -> Delivery<T> {
    match classify(msg, mask) {
        Delivery::Call { msg, from } => Delivery::Call {
            msg,
            from: from.bind_scope(scope),
        },
        other => other,
    }
}

/// Recognise a kernel-event wire shape gated by `mask`, or `None` to fall
/// through to the protocol decode. Borrow-only: produces owned/detached values.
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
        // Node-event tuples are an open BEAM protocol boundary. Only classify
        // structurally valid node identities; a node-like atom without the
        // `name@host` invariant remains available through `Foreign`.
        let node = NodeName::parse(elems[1].as_atom()?.atom().as_str()).ok()?;
        let info = if elems.len() == 3 {
            NodeInfo::decode(&elems[2])?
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
    if mask.contains(KernelMask::PG) && elems.len() == 4 {
        let subscription = elems[0].as_reference()?.clone();
        let join = match tag_name(&elems[1]) {
            Some("join") => true,
            Some("leave") => false,
            _ => return None,
        };
        let group = OwnedTerm::from_raw(&elems[2]);
        let pids = decode_pid_list(&elems[3])?;
        return Some(if join {
            Delivery::PgJoin {
                subscription,
                group,
                pids,
            }
        } else {
            Delivery::PgLeave {
                subscription,
                group,
                pids,
            }
        });
    }

    None
}

/// Decode a proper list of pids (`[Pid, ..]`), or `None` if any element is not
/// a pid or the list is improper. In that case the message is not the pg shape
/// we thought and falls through to [`classify`].
fn decode_pid_list(list: &Term) -> Option<Vec<Pid>> {
    let mut out = Vec::new();
    let mut cur = list;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.as_pid()?.clone());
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
        object: DownObject,
        reason: OwnedTerm,
    },
    Exit {
        pid: Pid,
        reason: OwnedTerm,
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
                // Preserve the whole envelope and do not expose a reply
                // capability when the request protocol does not match.
                Err(_) => Decision::Foreign,
            },
            // Malformed From tuple: not a call we can answer.
            None => Decision::Foreign,
        },
        (2, Some("$gen_cast")) => match T::decode(TermRef::new(&elems[1])) {
            Ok(m) => Decision::Cast(m),
            Err(_) => Decision::Foreign,
        },
        // {'DOWN', Ref, process, Pid | {Name, Node}, Reason}: process monitors
        // only. Port DOWN messages have no dedicated Delivery arm and fall
        // through to Info or Foreign.
        (5, Some("DOWN")) if tag_name(&elems[2]) == Some("process") => {
            match (elems[1].as_reference(), decode_down_object(&elems[3])) {
                (Some(mref), Some(object)) => Decision::Down {
                    mref: mref.clone(),
                    object,
                    reason: OwnedTerm::from_raw(&elems[4]),
                },
                _ => info_or_foreign::<T>(term),
            }
        }
        // {'EXIT', Pid, Reason}: a trap_exit link exit.
        (3, Some("EXIT")) => match elems[1].as_pid() {
            Some(pid) => Decision::Exit {
                pid: pid.clone(),
                reason: OwnedTerm::from_raw(&elems[2]),
            },
            None => info_or_foreign::<T>(term),
        },
        _ => info_or_foreign::<T>(term),
    }
}

/// Decode the fourth element of a process `DOWN` message.
fn decode_down_object(term: &Term) -> Option<DownObject> {
    if let Some(pid) = term.as_pid() {
        return Some(DownObject::Pid(pid.clone()));
    }

    let ReprView::Tuple(parts) = term.view() else {
        return None;
    };
    if parts.len() != 2 {
        return None;
    }
    let name = parts[0].as_atom()?.atom().clone();
    let node = NodeName::parse(parts[1].as_atom()?.atom().as_str()).ok()?;
    Some(DownObject::NameOnNode { name, node })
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
