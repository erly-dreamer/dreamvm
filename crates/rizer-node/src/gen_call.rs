use rizer_etf::Term;
use rizer_symbols::{Pid, Ref};

/// A decoded `'$gen_call'` envelope as it arrives in a `Mailbox` for a
/// named process.
///
/// Wire shape per `gen.erl:240-282`:
/// `{'$gen_call', {FromPid, Tag}, Request}` where `Tag` is either a bare
/// monitor `Reference` (local path) or `[alias | Mref]` (remote path, OTP 24+).
pub struct GenCallEnvelope {
    /// The caller's pid.
    pub from_pid: Pid,
    /// The reply tag (monitor ref or alias ref).
    pub tag: GenCallTag,
    /// The request payload term.
    pub request: Term,
}

/// The tag embedded in a `'$gen_call'` envelope.
pub enum GenCallTag {
    /// Local path: bare monitor reference.
    Mref(Ref),
    /// Remote path (OTP 24+): `[alias | Mref]` cons cell. Reply routes via
    /// `DOP_ALIAS_SEND` so it survives a timed-out monitor.
    Alias(Ref),
}

impl GenCallEnvelope {
    // chunk 3: decode '$gen_call' envelope
    /// Attempt to decode an inbound `MailboxEvent::Message` payload as a
    /// `'$gen_call'` envelope. Returns `None` if the term shape does not match.
    pub fn try_from_term(_term: &Term) -> Option<GenCallEnvelope> {
        None
    }
}
