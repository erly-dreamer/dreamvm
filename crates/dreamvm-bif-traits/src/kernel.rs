//! Kernel-event subscription vocabulary shared across the layer boundary
//! (v0.8 C7, `docs/rust-interop/04-messaging.md`).
//!
//! [`Sig`] and [`KernelMask`] live here (layer 5) rather than in the
//! higher-layer `dreamvm-messaging` because both the `Env` verbs
//! (`trap_signal` / `monitor_nodes` / `pg_monitor`, this crate) that SET a
//! subscription and `dreamvm-process`'s `ProcessFlags` (layer 6) that STORE the
//! mask must name them, while `dreamvm-messaging`'s `classify_with_kernel`
//! (layer 9) that READS them re-exports them. The same "shared type lives at
//! the lowest common layer" rule the [`ExportLookup`](crate::ExportLookup)
//! trait follows.

/// An OS signal a native process can trap with `Env::trap_signal`.
///
/// The closed set mirrors `os:set_signal/2`'s accepted signals (the BIF's
/// validation list in `dreamvm-bif-erlang`'s `stdlib`): arming any of these
/// sets the VM-wide OS disposition for that signal exactly as
/// `os:set_signal(Sig, handle)` does, then routes each occurrence to every
/// native subscriber as a signal delivery.
///
/// Like OTP, [`Stop`](Sig::Stop) and [`Info`](Sig::Info) are accepted for
/// symmetry with the BIF but never actually fire: `SIGSTOP` is uncatchable and
/// `SIGINFO` is not portable, so `os:set_signal` installs no handler for them
/// and no signal delivery ever carries them.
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

/// A bitmask of the kernel-event sources a native process has opted into.
///
/// One bit per source. `dreamvm-messaging`'s `classify_with_kernel` recognises
/// a source's wire shape ONLY when its bit is set; plain `classify` is exactly
/// the empty-mask case. The mask lives on the process (`ProcessFlags`), set by
/// the arming `Env` verbs and read by the receive machinery when it classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelMask(u8);

impl KernelMask {
    /// No kernel sources armed. Classification behaves like plain `classify`.
    pub const EMPTY: KernelMask = KernelMask(0);
    /// OS signals armed (`Env::trap_signal`).
    pub const SIGNALS: KernelMask = KernelMask(0b001);
    /// Node topology armed (`Env::monitor_nodes`).
    pub const NODES: KernelMask = KernelMask(0b010);
    /// pg group membership armed (`Env::pg_monitor`).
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
