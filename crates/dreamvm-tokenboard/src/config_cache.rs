//! A scheduler-bound native call to an ordinary Elixir `GenServer`.
//!
//! 1. [`gen_call_send`] mints the correlation ref, monitors the server, and
//!    emits OTP's local-infinity plain-ref envelope
//!    `{'$gen_call', {self(), Mref}, Req}`. The server is an ordinary Elixir
//!    `GenServer` (`DreamAcceptance.ConfigServer`) -- it has no idea its caller
//!    is Rust, and it replies with a plain `{:reply, Value, state}`.
//! 2. The BIF returns [`NativeOutcome::AwaitMailbox`]. The calling process parks
//!    `TrapWaiting` on that ref with a deadline. No scheduler thread is blocked,
//!    and the inbox scan only compares refs at OTP's fixed reply positions.
//! 3. The reply, timeout, or exit interruption resumes a single-use Rust
//!    continuation. It decodes the typed reply, removes the protocol monitor,
//!    and returns the application-facing result before bytecode continues.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::{Exception, MailboxAwait, MailboxAwaitEvent, NativeOutcome};
use dreamvm_messaging::{Dest, GenCallError, Request, gen_call_send};
use dreamvm_nif::{Bytes, Decode, Encode};
use dreamvm_term::{ReprView, Term};

/// The config server's request protocol. The Elixir server
/// on the other end reads exactly the wire it produces: `{:get, <<"key">>}`.
///
/// The declared `Reply` is `i64` because the server answers a plain integer.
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
/// - `{ok, Value}` -- the server replied and the Rust continuation decoded it.
/// - `{error, Reason}` -- the monitored server stopped before replying.
/// - `timeout` -- the deadline elapsed with no matching reply.
/// - `interrupted` -- a trapped exit interrupted the wait.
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

    // Monitor the server and send `{'$gen_call', {self, Mref}, Req}`.
    let refs = match gen_call_send(env, &server, ConfigCall::Get(key)) {
        Ok(refs) => refs,
        // The server died between `whereis` and the monitor: nothing to call and
        // no ref to await on -- the same `noproc` OTP raises for the same race.
        Err(GenCallError::NoProc) => return Err(noproc()),
        Err(GenCallError::SendFailed) => return Err(Exception::badarg_no_interner()),
    };

    let monitor = refs.monitor.inner().clone();
    let await_reply = MailboxAwait::resume(refs.watch(), deadline_ms, resume_config_reply)
        .with_monitor_cleanup(monitor, server, None);
    Ok(NativeOutcome::AwaitMailbox(await_reply))
}

fn resume_config_reply(event: MailboxAwaitEvent) -> Result<Term, Exception> {
    match event {
        MailboxAwaitEvent::TimedOut => Ok(atom("timeout")),
        MailboxAwaitEvent::Interrupted => Ok(atom("interrupted")),
        MailboxAwaitEvent::Message(message) => {
            let ReprView::Tuple(parts) = message.view() else {
                return Err(Exception::badarg_no_interner());
            };
            if parts.len() == 5
                && matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
            {
                return Ok(Term::tuple2(atom("error"), parts[4].clone()));
            }
            if parts.len() != 2 {
                return Err(Exception::badarg_no_interner());
            }
            let value = i64::decode(dreamvm_nif::TermRef::new(&parts[1]))
                .map_err(|_| Exception::badarg_no_interner())?;
            Ok(Term::tuple2(atom("ok"), Term::int(value)))
        }
    }
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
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
