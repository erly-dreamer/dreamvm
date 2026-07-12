//! Kernel events as [`Delivery`](crate::Delivery): OS signals, node topology,
//! and pg group membership delivered as ordinary mailbox messages (v0.8 C7,
//! `04-messaging.md` "The kernel is message-shaped").
//!
//! Each source is OPT-IN -- a native process arms it with an `Env` verb
//! (`trap_signal` / `monitor_nodes` / `pg_monitor`) which sets the matching
//! [`KernelMask`] bit on the process. [`classify_with_kernel`](crate::classify_with_kernel)
//! recognises a source's wire shape ONLY when its bit is set; an unsubscribed
//! process sees a `{nodeup, ..}`-shaped protocol term as ordinary
//! `Info`/`Foreign`, never as a kernel event. Nothing arrives unrequested.

use dreamvm_term::{OffHeapTerm, ReprView, Term};

/// An OS signal a native process can trap with `env.trap_signal`.
///
/// The closed set mirrors `os:set_signal/2`'s accepted signals (the BIF's
/// validation list in `dreamvm-bif-erlang`'s `stdlib`): arming any of these
/// sets the VM-wide OS disposition for that signal exactly as
/// `os:set_signal(Sig, handle)` does, then routes each occurrence to every
/// native subscriber as a [`Delivery::Signal`](crate::Delivery::Signal).
///
/// Like OTP, [`Stop`](Sig::Stop) and [`Info`](Sig::Info) are accepted for
/// symmetry with the BIF but never actually fire: `SIGSTOP` is uncatchable and
/// `SIGINFO` is not portable, so `os:set_signal` installs no handler for them
/// and no `Signal` delivery ever carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    /// `SIGHUP` -- `sighup`.
    Hup,
    /// `SIGQUIT` -- `sigquit`.
    Quit,
    /// `SIGABRT` -- `sigabrt`.
    Abrt,
    /// `SIGALRM` -- `sigalrm`.
    Alrm,
    /// `SIGTERM` -- `sigterm`.
    Term,
    /// `SIGUSR1` -- `sigusr1`.
    Usr1,
    /// `SIGUSR2` -- `sigusr2`.
    Usr2,
    /// `SIGCHLD` -- `sigchld`.
    Chld,
    /// `SIGSTOP` -- `sigstop`. Accepted but uncatchable; never delivered.
    Stop,
    /// `SIGTSTP` -- `sigtstp`.
    Tstp,
    /// `SIGCONT` -- `sigcont`.
    Cont,
    /// `SIGWINCH` -- `sigwinch`.
    Winch,
    /// `SIGINFO` -- `siginfo`. Accepted but non-portable; never delivered.
    Info,
}

impl Sig {
    /// The lowercase OTP signal atom name (`os:set_signal`'s spelling) this
    /// signal arms and arrives as.
    pub fn atom_name(self) -> &'static str {
        match self {
            Sig::Hup => "sighup",
            Sig::Quit => "sigquit",
            Sig::Abrt => "sigabrt",
            Sig::Alrm => "sigalrm",
            Sig::Term => "sigterm",
            Sig::Usr1 => "sigusr1",
            Sig::Usr2 => "sigusr2",
            Sig::Chld => "sigchld",
            Sig::Stop => "sigstop",
            Sig::Tstp => "sigtstp",
            Sig::Cont => "sigcont",
            Sig::Winch => "sigwinch",
            Sig::Info => "siginfo",
        }
    }

    /// Parse an OTP signal atom name back into a [`Sig`], or `None` for anything
    /// outside the accepted set. The inverse of [`atom_name`](Self::atom_name).
    pub fn from_atom_name(name: &str) -> Option<Sig> {
        Some(match name {
            "sighup" => Sig::Hup,
            "sigquit" => Sig::Quit,
            "sigabrt" => Sig::Abrt,
            "sigalrm" => Sig::Alrm,
            "sigterm" => Sig::Term,
            "sigusr1" => Sig::Usr1,
            "sigusr2" => Sig::Usr2,
            "sigchld" => Sig::Chld,
            "sigstop" => Sig::Stop,
            "sigtstp" => Sig::Tstp,
            "sigcont" => Sig::Cont,
            "sigwinch" => Sig::Winch,
            "siginfo" => Sig::Info,
            _ => return None,
        })
    }
}

/// The visibility class a monitored node reports in its topology `Info`
/// (`net_kernel:monitor_nodes/2`'s `node_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    /// A normally-connected node (`visible`).
    Visible,
    /// A hidden node -- `-hidden` / a C-node (`hidden`).
    Hidden,
}

/// Why a monitored node went down, from the `nodedown_reason` field of a
/// [`Delivery::NodeDown`](crate::Delivery::NodeDown) `Info` (present only on
/// nodedown; a nodeup carries none).
///
/// The named arms are the reasons DREAM's distribution emits
/// (`dreamvm-resources`'s `DistInboxNodeDownCause`); [`Foreign`](Self::Foreign)
/// keeps an unrecognised reason atom (or a non-atom reason) intact rather than
/// modelling the whole open world.
#[derive(Debug, Clone)]
pub enum NodeDownReason {
    /// `disconnect` -- an explicit `net_kernel:disconnect/1`.
    Disconnect,
    /// `net_tick_timeout` -- the peer missed its net-tick heartbeat.
    NetTickTimeout,
    /// `send_net_tick_failed` -- sending a net tick to the peer failed.
    SendNetTickFailed,
    /// `connection_closed` -- the distribution connection dropped or a frame
    /// was malformed.
    ConnectionClosed,
    /// An unrecognised reason, its original term intact.
    Foreign(OffHeapTerm),
}

impl NodeDownReason {
    /// Classify a `nodedown_reason` value term.
    fn from_term(term: &Term) -> NodeDownReason {
        match term.as_atom().map(|a| a.atom().as_str()) {
            Some("disconnect") => NodeDownReason::Disconnect,
            Some("net_tick_timeout") => NodeDownReason::NetTickTimeout,
            Some("send_net_tick_failed") => NodeDownReason::SendNetTickFailed,
            Some("connection_closed") => NodeDownReason::ConnectionClosed,
            _ => NodeDownReason::Foreign(OffHeapTerm::detach(term)),
        }
    }
}

/// The decoded topology `Info` carried by
/// [`NodeUp`](crate::Delivery::NodeUp) / [`NodeDown`](crate::Delivery::NodeDown).
///
/// Every field is optional: a bare `{nodeup, Node}` (no `Info`) decodes to an
/// all-`None` `NodeInfo`, and the native `monitor_nodes` verb subscribes with
/// the full-info form so [`connection_id`](Self::connection_id) /
/// [`node_type`](Self::node_type) are present on nodeup and
/// [`reason`](Self::reason) additionally on nodedown.
#[derive(Debug, Clone, Default)]
pub struct NodeInfo {
    /// The distribution connection id, if reported (`undefined` -> `None`).
    pub connection_id: Option<u64>,
    /// The peer's visibility class, if reported.
    pub node_type: Option<NodeType>,
    /// Why the node went down (nodedown only).
    pub reason: Option<NodeDownReason>,
}

impl NodeInfo {
    /// Decode a topology `Info` term -- either the proplist form
    /// (`[{connection_id, Id}, {node_type, Type}, {nodedown_reason, Reason}]`)
    /// or the OTP-26+ flat-map form. An unknown key is ignored.
    pub(crate) fn decode(info: &Term) -> NodeInfo {
        let mut out = NodeInfo::default();
        match info.view() {
            ReprView::Map(_) | ReprView::HamtMap(_) => {
                // Flat-map form: walk the key/value pairs.
                if let Some(pairs) = map_pairs(info) {
                    for (k, v) in pairs {
                        out.apply(k, v);
                    }
                }
            }
            _ => {
                // Proplist form: walk `[{Key, Value} | Rest]`.
                let mut cur = info;
                while let ReprView::Cons(head, tail) = cur.view() {
                    if let ReprView::Tuple(kv) = head.view()
                        && kv.len() == 2
                    {
                        out.apply(&kv[0], &kv[1]);
                    }
                    cur = tail;
                }
            }
        }
        out
    }

    /// Fold one `{Key, Value}` info pair into the accumulator.
    fn apply(&mut self, key: &Term, value: &Term) {
        match key.as_atom().map(|a| a.atom().as_str()) {
            Some("connection_id") => self.connection_id = value.as_int().map(|i| i as u64),
            Some("node_type") => {
                self.node_type = match value.as_atom().map(|a| a.atom().as_str()) {
                    Some("visible") => Some(NodeType::Visible),
                    Some("hidden") => Some(NodeType::Hidden),
                    _ => None,
                }
            }
            Some("nodedown_reason") => self.reason = Some(NodeDownReason::from_term(value)),
            _ => {}
        }
    }
}

/// Collect a map term's key/value pairs (small sorted map or HAMT), or `None`
/// if the term is not a map.
fn map_pairs(term: &Term) -> Option<Vec<(&Term, &Term)>> {
    match term.view() {
        ReprView::Map(sm) => Some(sm.iter().map(|(k, v)| (k, v)).collect()),
        ReprView::HamtMap(hm) => Some(hm.iter().collect()),
        _ => None,
    }
}

/// A bitmask of the kernel-event sources a native process has opted into.
///
/// One bit per source. [`classify_with_kernel`](crate::classify_with_kernel)
/// recognises a source's wire shape ONLY when its bit is set;
/// [`classify`](crate::classify) is exactly `classify_with_kernel(msg,
/// KernelMask::EMPTY)`. The mask lives on the process (set by the arming `Env`
/// verbs) and is read by the receive machinery when it classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelMask(u8);

impl KernelMask {
    /// No kernel sources armed. Classification behaves exactly like the plain
    /// [`classify`](crate::classify).
    pub const EMPTY: KernelMask = KernelMask(0);
    /// OS signals armed (`env.trap_signal`).
    pub const SIGNALS: KernelMask = KernelMask(0b001);
    /// Node topology armed (`env.monitor_nodes`).
    pub const NODES: KernelMask = KernelMask(0b010);
    /// pg group membership armed (`env.pg_monitor`).
    pub const PG: KernelMask = KernelMask(0b100);

    /// Whether every bit of `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: KernelMask) -> bool {
        self.0 & other.0 == other.0
    }

    /// This mask with `other`'s bits set.
    #[inline]
    pub const fn with(self, other: KernelMask) -> KernelMask {
        KernelMask(self.0 | other.0)
    }

    /// This mask with `other`'s bits cleared.
    #[inline]
    pub const fn without(self, other: KernelMask) -> KernelMask {
        KernelMask(self.0 & !other.0)
    }

    /// Whether no source is armed.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for KernelMask {
    type Output = KernelMask;
    #[inline]
    fn bitor(self, rhs: KernelMask) -> KernelMask {
        self.with(rhs)
    }
}
