//! `config_cache` -- the IN-SCHEDULER SPECIALIST of acceptance element 4(b):
//! a native gen_call round trip over the A5 NATIVE AWAIT seam
//! (`docs/rust-interop/09-acceptance.md`, `04-messaging.md`).
//!
//! # What this is, and why it gates
//!
//! Element 4 wants the same synchronous call made under BOTH physics. Physics
//! (a) is the off-VM channel-alias wait (an R1 `Node::call` from a Home-1
//! callback). Physics (b) -- this module -- is the latency-coupled shape that
//! runs ON the scheduler thread and parks on the MAILBOX:
//!
//! 1. [`gen_call_send`] mints the correlation ref, monitors the server, and
//!    emits OTP's local-infinity plain-ref envelope
//!    `{'$gen_call', {self(), Mref}, Req}`. The server is an ORDINARY Elixir
//!    `GenServer` (`DreamAcceptance.ConfigServer`) -- it has no idea its caller
//!    is Rust, and it replies with a plain `{:reply, Value, state}`.
//! 2. The BIF returns [`NativeOutcome::AwaitMailbox`], the one new VM seam of
//!    v0.8 (A5): the calling process parks `TrapWaiting` watching that ref, with
//!    a deadline. No scheduler thread is blocked; no user code runs in the
//!    inbox path (matching is ref-EQUALITY at the fixed tuple position OTP's own
//!    reply shape puts the ref at).
//! 3. The reply arrives, the slot-entry scan matches it, and the parked process
//!    resumes with `{ok, {Mref, Value}}` in `X[0]` -- or the atom `timeout` if
//!    the deadline elapsed first.
//!
//! This is A5's v0.8-GATING consumer (the fiber tier consumes the same seam but
//! does not gate). It is the reason the seam exists.
//!
//! # Two things the shipped seam does NOT give this tier -- stated, not hidden
//!
//! **The native never sees its own reply.** `AwaitMailbox` resolves into the
//! calling process's `X[0]`, which IS the BIF call's return value: there is no
//! hook that re-enters the native body with the matched message. So this
//! specialist cannot decode the reply into a typed `Reply`, cannot populate a
//! native cache with it, and cannot strip the correlation ref off the wire tuple
//! -- the `{ok, {Mref, Value}}` shape reaches BEAM verbatim. (The FIBER tier,
//! being `CanSuspend`, resumes inside the Rust body and does decode its reply.
//! The BIF pole cannot: a BIF expresses waiting through its RETURN VALUE, and it
//! only has one.) That is why this module is a config FETCH and not the
//! config CACHE the acceptance sketch names -- a cache would need the fetched
//! value back in Rust.
//!
//! **The monitor is the caller's to release.** `gen_call_send` monitors the
//! server (that is what mints the correlation ref, and it is what OTP's
//! `gen:do_call/4` does). OTP then demonitors with `[flush]` after the reply --
//! on the caller's own stack, which this body cannot reach for the same reason.
//! So the returned ref is handed back to the BEAM caller, and the caller
//! demonitors it (the demo's LiveView does). Both consequences are the same root
//! gap: a BIF-tier native await has no resume.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::{Exception, MailboxAwait, NativeOutcome};
use dreamvm_messaging::{Dest, GenCallError, Request, gen_call_send};
use dreamvm_nif::{Bytes, Decode, Encode};
use dreamvm_term::{ReprView, Term};

/// The config server's request protocol -- ONE definition, and the Elixir server
/// on the other end reads exactly the wire it produces: `{:get, <<"key">>}`.
///
/// The declared `Reply` is `i64` because the server answers a plain integer. It
/// is nominal at this tier (the BIF pole never decodes its own reply -- see the
/// module docs); it is load-bearing for any `CanSuspend` consumer of the same
/// protocol, which is exactly why the protocol is typed here rather than
/// hand-built as a term.
#[derive(Encode, Decode, Request, Clone)]
#[reply(i64)]
pub enum ConfigCall {
    /// `{:get, Key}` -- read a configuration value by key.
    Get(Bytes),
}

/// The registered name of the config server the specialist calls.
const CONFIG_SERVER: &str = "config_server";

/// `ExTokenize.config_fetch/2` -- fetch a config value from the config server,
/// synchronously, from inside the scheduler, over the native await seam.
///
/// `key` is a binary; `timeout_ms` is a non-negative integer deadline or the
/// atom `infinity`. Returns:
///
/// - `{ok, {Ref, Value}}` -- the server replied. `Ref` is the correlation ref
///   AND the monitor ref (the plain-ref form uses one ref for both), which the
///   caller should `erlang:demonitor(Ref, [flush])`.
/// - `timeout` -- the deadline elapsed with no matching reply.
///
/// A missing config server is `error:noproc` -- the honest BEAM answer for a
/// call to a name nothing is registered under, and the same one
/// `gen_server:call/2` raises.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
#[bif(
    module = "Elixir.ExTokenize",
    name = "config_fetch",
    arity = 2,
    cost = 100,
    wants_env = true
)]
fn config_fetch(
    env: &mut dyn EnvOps,
    key: Term,
    timeout_ms: Term,
) -> Result<NativeOutcome, Exception> {
    let ReprView::Binary(bytes) = key.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let key = Bytes::from(bytes.to_vec());

    // A deadline of `infinity` is `None` -- the seam's own spelling, and the
    // reason a native await is not a hidden `receive..after 5000`.
    let deadline_ms = match timeout_ms.view() {
        ReprView::Int(ms) if ms >= 0 => Some(ms as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let server = Dest::Name(erly_symbols::Atom::known(CONFIG_SERVER))
        .resolve(env)
        .map_err(|_| noproc())?;

    // The SEND half of the round trip: monitor + `{'$gen_call', {self, Mref}, Req}`.
    let refs = match gen_call_send(env, &server.0, ConfigCall::Get(key)) {
        Ok(refs) => refs,
        // The server died between `whereis` and the monitor: nothing to call and
        // no ref to await on -- the same `noproc` OTP raises for the same race.
        Err(GenCallError::NoProc) => return Err(noproc()),
        Err(GenCallError::SendFailed) => return Err(Exception::badarg_no_interner()),
    };

    // The AWAIT half: park on the mailbox watching exactly those refs. The
    // process resumes with `{ok, Msg}` (the matched reply) or `timeout`.
    Ok(NativeOutcome::AwaitMailbox(MailboxAwait::new(
        refs.watch(),
        deadline_ms,
    )))
}

/// `error:noproc` -- a call to a name nothing is registered under.
fn noproc() -> Exception {
    Exception::error(Term::atom(erly_symbols::Atom::known("noproc")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_nif::{TermBuilder, TermRef};

    /// The wire the Elixir `ConfigServer` matches on is `{:get, <<"key">>}` --
    /// a tagged tuple with a BINARY payload. `Bytes` (not `Vec<u8>`, which is a
    /// LIST on the wire) is what makes that true, and an Elixir clause
    /// `handle_call({:get, key}, _, _)` with a binary key would silently never
    /// match if this drifted.
    #[test]
    fn the_config_get_request_encodes_as_a_tagged_tuple_with_a_binary_key() {
        let mut b = TermBuilder::new();
        ConfigCall::Get(Bytes::from(b"max_doc_bytes".to_vec())).encode(&mut b);
        let term = b.finish();

        let ReprView::Tuple(elems) = term.view() else {
            panic!("a `Get` must be a tagged TUPLE on the wire: {term:?}");
        };
        assert_eq!(elems.len(), 2);
        let ReprView::Atom(tag) = elems[0].view() else {
            panic!("element 0 must be the atom `get`");
        };
        assert_eq!(tag.atom().as_str(), "get");
        let ReprView::Binary(key) = elems[1].view() else {
            panic!(
                "element 1 must be a BINARY -- an Elixir `<<\"key\">>` clause \
                    would never match a list: {term:?}"
            );
        };
        assert_eq!(key.to_vec(), b"max_doc_bytes".to_vec());
    }

    /// The reply the specialist declares is what the Elixir server actually
    /// sends: a plain integer.
    #[test]
    fn the_declared_reply_decodes_the_servers_plain_integer() {
        let reply = Term::int(8_388_608);
        let value = TermRef::new(&reply)
            .decode::<<ConfigCall as Request>::Reply>()
            .expect("the server's plain integer must decode as the declared Reply");
        assert_eq!(value, 8_388_608);
    }
}
