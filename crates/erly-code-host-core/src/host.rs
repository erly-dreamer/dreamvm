//! [`CodeHost`]: the substrate-generic `code_server` host.
//!
//! Registers `code_server` on a [`NodeSubstrate`], routes inbound
//! [`SubstrateEvent`] messages for the `{code_call, Pid, Req}` internal
//! protocol and `SubstrateEvent::GenCall` envelopes, dispatches recognised
//! requests against the consumer-supplied module table, and replies through
//! the substrate. Generic over `S: NodeSubstrate` (ADR 0034). Never bound to
//! a concrete `erly-node`; DREAM consumes this crate directly without pulling
//! in `erly-node-blocking` or `erly-node-tokio`.
//!
//! Reference: `kernel/src/code_server.erl` (request protocol, name
//! registration, catch-all no-reply behaviour).

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, Pid};

use crate::error::CodeHostError;
use crate::module_table::ModuleEntry;

// ---------------------------------------------------------------------------
// CodeHost
// ---------------------------------------------------------------------------

/// A substrate-generic `code_server` host.
///
/// Registers itself as `code_server` on the provided [`NodeSubstrate`] and
/// handles inbound [`SubstrateEvent`]s for the code-server protocol:
///
/// - [`SubstrateEvent::Message`] containing `{code_call, CallerPid, Req}` --
///   the internal `code_server` protocol used by local processes. Reply:
///   `{code_server, Reply}` sent directly to the caller.
/// - [`SubstrateEvent::GenCall`] -- `gen_server:call` style queries from
///   peer nodes via `rpc:call` or direct `gen_server:call`. Reply via
///   [`NodeSubstrate::reply_gen_call`].
///
/// Unrecognised request shapes produce **no reply**, matching OTP's
/// `code_server:handle_call/3` catch-all (`{noreply, S}` at
/// `code_server.erl:383-385`).
///
/// `code:is_loaded/1` is NOT served over the `{code_call, ...}` protocol or
/// over `gen_server:call`. In OTP, `code:is_loaded/1` is a direct ETS lookup
/// (`code.erl:755` -> `code_server:is_loaded/1` at `code_server.erl:75-79`),
/// bypassing `gen_server` entirely. An inbound `{code_call, _, {is_loaded, M}}`
/// or `{'$gen_call', _, {is_loaded, M}}` hits the catch-all
/// (`code_server.erl:383-385`) and returns `{noreply, S}` with no reply. The
/// host stays faithful: `is_loaded` over code_call or gen_call falls through
/// to the no-reply path. Consumers query loaded status via the direct
/// [`CodeHost::is_loaded`] method.
///
/// # Why parameterized by the mailbox type `M`, not the substrate `S`
///
/// The host owns a registered named pid (`code_server`) and must hold that
/// pid's mailbox to receive inbound events. The natural shape would be
/// `CodeHost<S: NodeSubstrate>` storing `S::Mailbox` -- but that breaks the
/// tokio runtime: `erly-node-tokio` implements `NodeSubstrate` on a
/// **transient** `NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive
/// iteration), so `CodeHost<NodeSubstrateGuard<'a>>` would be bound to a
/// single lock acquisition's lifetime and could never persist. Parameterizing
/// by the mailbox type `M` (which carries no lifetime: `Mailbox` for
/// blocking, `AsyncMailbox` for tokio, `()` for a foreign stub) keeps the
/// host long-lived while the substrate-touching methods stay generic over any
/// `S: NodeSubstrate<Mailbox = M>` acquired transiently at call time. This is
/// the pattern every mailbox-owning substrate-generic host must use; see
/// `erly_file_host_core::FileHost`'s doc comment for the canonical
/// explanation (that crate is not a dependency; see `erly-code-host-core.md`).
///
/// # Module table
///
/// The consumer supplies a `Vec<ModuleEntry>` at construction. The host builds
/// an internal `HashMap<Atom, ModuleEntry>` for O(1) lookups. The table is
/// read-only; dynamic loading is deferred (see scope doc).
///
/// # OTP reference
///
/// `code_server:call/1` in `code_server.erl:162-171` uses
/// `{code_call, Pid, Req}`. The host registers the `code_server` name per
/// `code_server.erl:226-229`. Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct CodeHost<M> {
    pid: Pid,
    mailbox: M,
    table: HashMap<Atom, ModuleEntry>,
}

impl<M> std::fmt::Debug for CodeHost<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeHost")
            .field("pid", &self.pid)
            .field("modules", &self.table.len())
            .finish_non_exhaustive()
    }
}

impl<M> CodeHost<M> {
    /// Register the host as `code_server` on the given substrate.
    ///
    /// This is the `with_substrate` constructor (ADR-0034-canonical shape for
    /// generic hosts). Uses [`NodeSubstrate::spawn_local_named`] to atomically
    /// allocate the pid and register the name in one step, eliminating the
    /// window where a two-step `spawn_local` + `register` leaves an orphan pid
    /// when `register` fails.
    ///
    /// Generic over any `S: NodeSubstrate` whose `Mailbox` is this host's `M`,
    /// so the returned host outlives the (possibly transient) substrate borrow.
    ///
    /// # Errors
    ///
    /// Returns [`CodeHostError::Substrate`] if `spawn_local_named` fails --
    /// typically because `code_server` is already registered. Consumers
    /// wanting to distinguish that case pattern-match on the substrate's
    /// typed error (for the shipped nodes,
    /// `NodeError::NameAlreadyRegistered { name, .. }` with `name ==
    /// code_server_atom()`).
    pub fn with_substrate<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
        modules: Vec<ModuleEntry>,
    ) -> Result<Self, CodeHostError<S::Error>> {
        let options = SpawnOptions { trap_exit: false };
        let name = code_server_atom();
        let (pid, mailbox) = substrate
            .spawn_local_named(name, options)
            .map_err(CodeHostError::Substrate)?;

        let table: HashMap<Atom, ModuleEntry> =
            modules.into_iter().map(|e| (e.module.clone(), e)).collect();

        Ok(Self {
            pid,
            mailbox,
            table,
        })
    }

    /// The host's own pid (its registered `code_server` process identity).
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// The mailbox handle (mutable).
    ///
    /// A real driver reads this to produce [`SubstrateEvent`]s; the stub test
    /// driver feeds synthetic events directly via [`handle_event`](Self::handle_event).
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    /// Handle one driver-fed event.
    ///
    /// Dispatches:
    ///
    /// - [`SubstrateEvent::Message`] -- decoded as `{code_call, Pid, Req}` if
    ///   the shape matches; on a recognised `Req`, sends
    ///   `{code_server, Reply}` to the caller. Unrecognised requests produce
    ///   no reply (`code_server.erl:383-385` catch-all). Non-matching
    ///   `Message` terms are silently ignored.
    /// - [`SubstrateEvent::GenCall`] -- dispatches the request; on a
    ///   recognised request, replies via `substrate.reply_gen_call`.
    ///   Unrecognised requests produce no reply (same catch-all faithfulness).
    /// - All other event types are silently ignored (matching OTP's
    ///   `gen_server` default clause).
    ///
    /// Returns [`CodeHostEvent::Replied`] when a `code_call` message was
    /// dispatched and a reply was sent; returns `None` for all other paths
    /// (ignored events, no-reply paths, gen_call replies).
    ///
    /// # Errors
    ///
    /// Returns [`CodeHostError::Substrate`] only if a substrate `send` or
    /// `reply_gen_call` fails.
    pub fn handle_event<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>> {
        match event {
            SubstrateEvent::Message(term) => self.handle_code_call_message(substrate, term),
            SubstrateEvent::GenCall { envelope } => {
                if let Some(reply) = self.dispatch_request(&envelope.request) {
                    substrate
                        .reply_gen_call(&envelope, reply)
                        .map_err(CodeHostError::Substrate)?;
                }
                // Unrecognised gen_call requests: no reply (code_server.erl:383-385).
                Ok(None)
            }
            _ => {
                // Not a code_call or gen_call -- silently ignore.
                Ok(None)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Internal handlers
    // -----------------------------------------------------------------------

    /// Handle `{code_call, CallerPid, Req}` messages.
    ///
    /// These come from local processes calling `code_server:call(Req)`.
    /// Reference: `code_server.erl:162-171`.
    fn handle_code_call_message<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        term: Term,
    ) -> Result<Option<CodeHostEvent>, CodeHostError<S::Error>> {
        // Shape: {code_call, CallerPid, Request}
        let elements = match &term {
            Term::Tuple(e) if e.len() == 3 => e,
            _ => return Ok(None),
        };
        let is_code_call = matches!(&elements[0], Term::Atom(a) if a.as_str() == "code_call");
        if !is_code_call {
            return Ok(None);
        }
        let caller_pid = match &elements[1] {
            Term::Pid(p) => p.clone(),
            _ => return Ok(None),
        };
        let request = elements[2].clone();
        let Some(reply) = self.dispatch_request(&request) else {
            // Unrecognised request: OTP's code_server returns {noreply, S}
            // (handle_call(Other,_From,S) at code_server.erl:383-385).
            // No reply is sent; the caller receives nothing.
            return Ok(None);
        };

        // Reply: {code_server, Reply}
        let reply_term = Term::Tuple(vec![Term::Atom(code_server_atom()), reply]);
        let target = if substrate.is_local_pid(&caller_pid) {
            erly_node_substrate::SendTarget::LocalPid(caller_pid.clone())
        } else {
            erly_node_substrate::SendTarget::RemotePid(caller_pid.clone())
        };
        substrate
            .send(target, reply_term)
            .map_err(CodeHostError::Substrate)?;
        Ok(Some(CodeHostEvent::Replied { caller: caller_pid }))
    }

    /// Dispatch a single code-server request to the module table.
    ///
    /// Returns `Some(reply)` for recognised requests; `None` for unrecognised
    /// ones. OTP's `code_server:handle_call/3` returns `{noreply, S}` (no
    /// reply) for unrecognised calls (`code_server.erl:383-385`), so callers
    /// must not send when `None` is returned.
    ///
    /// Only `get_object_code` is served here. `code:is_loaded/1` is NOT a
    /// code_call op in OTP -- it is a direct ETS lookup
    /// (`code.erl:755` -> `code_server.erl:75-79`), so `{is_loaded, Mod}`
    /// has no `handle_call/3` clause and hits the catch-all. The host stays
    /// faithful: `is_loaded` over code_call or gen_call falls through to the
    /// no-reply path. Consumers query loaded status via [`CodeHost::is_loaded`].
    fn dispatch_request(&self, request: &Term) -> Option<Term> {
        let elements = match request {
            Term::Tuple(e) if e.len() == 2 => e,
            _ => return None,
        };
        let op = match &elements[0] {
            Term::Atom(a) => a.as_str().to_owned(),
            _ => return None,
        };
        let module = match &elements[1] {
            Term::Atom(a) => a.clone(),
            _ => return None,
        };

        match op.as_str() {
            "get_object_code" => Some(self.get_object_code(&module)),
            _ => None,
        }
    }

    /// `code:get_object_code(Module)` implementation.
    ///
    /// Returns `{Module, Binary, Filename}` if the module is in the table,
    /// or `error` if not.
    ///
    /// Reference: `code_server.erl:358-363` (handle_call clause).
    pub fn get_object_code(&self, module: &Atom) -> Term {
        match self.table.get(module) {
            Some(entry) => {
                let binary = Term::Binary(entry.object_code.clone());
                let filename = path_to_charlist(&entry.source_path);
                Term::Tuple(vec![Term::Atom(module.clone()), binary, filename])
            }
            None => error_atom(),
        }
    }

    /// `code:is_loaded(Module)` implementation (host-side `code_server:is_loaded`).
    ///
    /// Returns `{file, Filename}` if the module is in the table, or `false`.
    ///
    /// This is a direct lookup, NOT served over the `{code_call, ...}` protocol
    /// or `gen_server:call`. Reference: `code_server.erl:75-79`.
    pub fn is_loaded(&self, module: &Atom) -> Term {
        match self.table.get(module) {
            Some(entry) => {
                let file_atom = Atom::from_utf8(b"file").expect("static atom");
                let filename = path_to_charlist(&entry.source_path);
                Term::Tuple(vec![Term::Atom(file_atom), filename])
            }
            None => {
                let false_atom = Atom::from_utf8(b"false").expect("static atom");
                Term::Atom(false_atom)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public event type
// ---------------------------------------------------------------------------

/// An event surfaced to the consumer's drive loop by [`CodeHost`].
#[derive(Debug)]
pub enum CodeHostEvent {
    /// A `{code_call, ...}` message was handled and a reply was sent.
    Replied {
        /// The caller's pid.
        caller: Pid,
    },
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn code_server_atom() -> Atom {
    Atom::from_utf8(b"code_server").expect("static atom")
}

fn error_atom() -> Term {
    Term::Atom(Atom::from_utf8(b"error").expect("static atom"))
}

/// Encode a [`std::path::Path`] as an OTP charlist (list of codepoint integers).
///
/// OTP `code_server` returns `file:filename()` which over dist is a charlist.
/// Reference: `code_server.erl` / `code.erl`; `file:filename()` uses charlists
/// for legacy reasons. See `erly-code`'s `decode_charlist_path` for the inverse.
fn path_to_charlist(path: &std::path::Path) -> Term {
    let s = path.to_string_lossy();
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}
