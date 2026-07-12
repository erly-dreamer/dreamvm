//! [`gen_call_send`] -- the internal gen_call CLIENT wire helper the tiers wrap.

use dreamvm_bif_traits::EnvOps;
use dreamvm_term::{Pid as TermPid, Ref as TermRef, Term};

use crate::request::Request;

/// The correlation refs [`gen_call_send`] hands back. The caller wraps the
/// AWAIT half per physics: the in-scheduler specialist builds a
/// `NativeOutcome::AwaitMailbox` watching these ([`GenCallRefs::watch`]); an
/// off-VM caller waits on the R1 channel-alias (C3). See [`gen_call_send`].
#[derive(Debug, Clone)]
pub struct GenCallRefs {
    /// The reply ref -- matched at element 0 of the `{Ref, Reply}` reply.
    pub reply: TermRef,
    /// The monitor ref -- matched at element 1 of `{'DOWN', Ref, ..}`. Equal to
    /// [`reply`](Self::reply) in the local-infinity form (one ref serves both).
    pub monitor: TermRef,
}

impl GenCallRefs {
    /// The refs to watch on the A5 await, de-duplicated (in the local-infinity
    /// form the reply and monitor refs are the same ref).
    pub fn watch(&self) -> Vec<TermRef> {
        if self.reply == self.monitor {
            vec![self.reply.clone()]
        } else {
            vec![self.reply.clone(), self.monitor.clone()]
        }
    }
}

/// Why [`gen_call_send`] could not issue the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenCallError {
    /// The server could not be monitored (not alive, or not a local process):
    /// there is no one to call and no ref to await on.
    NoProc,
    /// `erlang:send` of the request rejected the target as structurally invalid.
    SendFailed,
}

/// Mint the client correlation ref, emit the `$gen_call` request to `server`,
/// and hand back the refs to await on (`04-messaging.md`; internal -- tiers
/// wrap it).
///
/// This emits OTP's **local-infinity plain-ref From form**
/// (`{'$gen_call', {self, Mref}, Req}`), where `Mref = monitor(process,
/// Server)` is BOTH the reply tag and the DOWN ref (`gen.erl` `do_call/4`,
/// lines 239-250). Its reply `{Mref, Reply}` is exactly the shape the shipped
/// A5 `take_matching` scan matches at tuple element 0 -- so the in-scheduler
/// specialist can park on it. (The alias-form From `{self, [alias|Ref]}` is the
/// OFF-VM caller path over the R1 channel-alias, C3; it needs an alias-mint
/// `Env` verb and an A5 scan that probes inside `[alias|Ref]`, neither of which
/// the shipped in-scheduler seam provides -- see the crate doc.)
/// The `Env` is taken as `&mut E where E: EnvOps + ?Sized`, not as a concrete
/// `&mut Env<..>`: the ONLY production `Env`-holder is a `#[bif(wants_env)]`
/// body, which holds the object-safe erasure `&mut dyn EnvOps` (the layer DAG
/// forces it -- see `dreamvm-bif-traits`'s `env_bif` module). A vocabulary
/// generic over the concrete `Env` would therefore be unreachable from the one
/// context that can call it. `?Sized` is what admits `dyn EnvOps`; a concrete
/// `Env` still satisfies the bound through its blanket `EnvOps` impl, so the
/// in-scheduler specialist and a future `CanSuspend` fiber body share ONE
/// spelling.
pub fn gen_call_send<E: EnvOps + ?Sized, R: Request>(
    env: &mut E,
    server: &erly_symbols::Pid,
    req: R,
) -> Result<GenCallRefs, GenCallError> {
    // Monitoring the server both mints the correlation ref and gives the caller
    // the DOWN it needs if the server dies mid-call (the OTP local-infinity
    // do_call contract). `None` means the server is not a monitorable local
    // process -- nothing to call.
    let mref = env.monitor(server).ok_or(GenCallError::NoProc)?;
    let self_pid = env.self_pid();

    // {'$gen_call', {self(), Mref}, Req}
    let tag = Term::reference(TermRef::new(mref.clone()));
    let from = Term::tuple2(Term::pid(TermPid::new(self_pid)), tag);
    let req_term = dreamvm_nif::encode_owned_to_term(req);
    let envelope = Term::tuple3(gen_call_atom(), from, req_term);

    env.send(&Term::pid(TermPid::new(server.clone())), envelope)
        .map_err(|_| GenCallError::SendFailed)?;

    let mref = TermRef::new(mref);
    Ok(GenCallRefs {
        reply: mref.clone(),
        monitor: mref,
    })
}

/// The atom `'$gen_call'` (first-party name -> untabled; bounded by the type).
#[inline]
fn gen_call_atom() -> Term {
    Term::atom(erly_symbols::Atom::known("$gen_call"))
}
