//! [`CodeHost`]: responds to peer code-server queries on a blocking [`Node`].

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_blocking::{
    GenCallEnvelope, Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeEvent,
};
use erly_symbols::{Atom, Pid};

use crate::error::CodeHostError;
use crate::module_table::ModuleEntry;

// ---------------------------------------------------------------------------
// CodeHost
// ---------------------------------------------------------------------------

/// Handles inbound code-server queries on a blocking [`Node`].
///
/// `CodeHost` registers a local pid as `code_server` and handles incoming
/// queries against a consumer-supplied module table. The host responds to:
///
/// - `{code_call, CallerPid, {get_object_code, Module}}` -- the internal
///   code_server protocol used by local processes. Reply:
///   `{code_server, {Module, Binary, Filename}}` or `{code_server, error}`.
/// - `MailboxEvent::GenCall { envelope }` where request is
///   `{get_object_code, Module}` -- gen_server:call style queries from peer
///   nodes via `rpc:call` or direct gen_server:call.
///   Reply via `Node::reply_gen_call`.
///
/// `code:is_loaded/1` is NOT served over the `{code_call, ...}` protocol or
/// over gen_server:call. In OTP, `code:is_loaded/1` is a direct ETS lookup
/// (`code.erl:755` -> `code_server:is_loaded/1` at `code_server.erl:75-79`),
/// bypassing gen_server entirely. An inbound `{code_call, _, {is_loaded, M}}`
/// or `{'$gen_call', _, {is_loaded, M}}` hits the catch-all in
/// `code_server:handle_call/3` (code_server.erl:383-385) which logs and
/// returns `{noreply, S}` with no reply. The host stays faithful: `is_loaded`
/// over code_call or gen_call falls through to the no-reply path. Consumers
/// query loaded status via the direct `CodeHost::is_loaded` method.
///
/// # Module table
///
/// The consumer supplies a `Vec<ModuleEntry>` at construction. The host builds
/// an internal `HashMap<Atom, ModuleEntry>` for O(1) lookups. The table is
/// read-only; dynamic loading is deferred (see scope doc).
///
/// # Drive loop integration
///
/// ```ignore
/// let modules = vec![ModuleEntry {
///     module: atom("mymod"),
///     object_code: std::fs::read("mymod.beam")?,
///     source_path: PathBuf::from("/path/to/mymod.beam"),
/// }];
/// let mut code = CodeHost::with_node(&mut node, modules)?;
///
/// loop {
///     let events = node.poll(timeout);
///     code.handle_node_events(&events, &mut node)?;
///     while let Ok(Some(event)) = code.mailbox().try_recv() {
///         code.handle_mailbox_event(event, &mut node)?;
///     }
/// }
/// ```
///
/// # OTP reference
///
/// `code_server:call/1` in `code_server.erl:162-171` uses `{code_call, Pid, Req}`.
/// The host registers the `code_server` name per `code_server.erl:226-229`.
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct CodeHost {
    /// The local pid registered as `code_server`.
    #[allow(dead_code)]
    pub(crate) self_pid: Pid,
    /// The mailbox for the registered pid.
    pub(crate) mailbox: Mailbox,
    /// Module table (module atom -> entry).
    table: HashMap<Atom, ModuleEntry>,
}

impl std::fmt::Debug for CodeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeHost")
            .field("self_pid", &self.self_pid)
            .field("modules", &self.table.len())
            .finish_non_exhaustive()
    }
}

impl CodeHost {
    /// Create a `CodeHost` and register it as `code_server` on the node.
    ///
    /// Allocates a local pid, subscribes a mailbox, and registers the pid
    /// under the `code_server` atom. Returns `Err(AlreadyRegistered)` if
    /// `code_server` is already taken.
    ///
    /// # Parameters
    ///
    /// - `node`: the blocking node to host the code server in.
    /// - `modules`: the module table. Duplicates (same atom) are deduplicated
    ///   by keeping the last entry.
    pub fn with_node(node: &mut Node, modules: Vec<ModuleEntry>) -> Result<Self, CodeHostError> {
        let code_server_atom = code_server_atom();
        let self_pid = node.local_pid();
        let options = MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        };
        let mailbox = node
            .subscribe_with_options(self_pid.clone(), options)
            .expect("fresh pid should not already have a mailbox");

        // Register the pid as `code_server`. Fails if already taken.
        node.register_name(code_server_atom, self_pid.clone())
            .map_err(|_| CodeHostError::AlreadyRegistered)?;

        let table: HashMap<Atom, ModuleEntry> =
            modules.into_iter().map(|e| (e.module.clone(), e)).collect();

        Ok(CodeHost {
            self_pid,
            mailbox,
            table,
        })
    }

    /// Return a reference to the host's mailbox.
    pub fn mailbox(&mut self) -> &mut Mailbox {
        &mut self.mailbox
    }

    /// Return the `code_server` pid.
    pub fn pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Process a single mailbox event.
    ///
    /// Handles:
    /// - `Message({code_call, CallerPid, Req})` -- internal protocol.
    /// - `GenCall { envelope }` -- gen_server:call style (from `rpc:call` etc).
    ///
    /// All other event types are silently ignored.
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<Option<CodeHostEvent>, CodeHostError> {
        match event {
            MailboxEvent::Message(term) => {
                if let Some(ev) = self.handle_code_call_message(term, node)? {
                    return Ok(Some(ev));
                }
            }
            MailboxEvent::GenCall { envelope } => {
                self.handle_gen_call(envelope, node)?;
            }
            _ => {}
        }
        Ok(None)
    }

    /// Process `NodeEvent`s from `Node::poll`.
    ///
    /// No-op for `CodeHost`; signals flow through the mailbox.
    pub fn handle_node_events(
        &mut self,
        _events: &[NodeEvent],
        _node: &mut Node,
    ) -> Result<(), CodeHostError> {
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal handlers
    // -----------------------------------------------------------------------

    /// Handle `{code_call, CallerPid, Req}` messages.
    ///
    /// These come from local processes calling `code_server:call(Req)`.
    /// Reference: `code_server.erl:162-171`.
    fn handle_code_call_message(
        &mut self,
        term: Term,
        node: &mut Node,
    ) -> Result<Option<CodeHostEvent>, CodeHostError> {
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
        let target = if caller_pid.node().as_str() == node.name().as_str() {
            erly_node_blocking::SendTarget::LocalPid(caller_pid.clone())
        } else {
            erly_node_blocking::SendTarget::RemotePid(caller_pid.clone())
        };
        node.send(target, reply_term)?;
        Ok(Some(CodeHostEvent::Replied { caller: caller_pid }))
    }

    /// Handle gen_server:call envelopes (from remote `rpc:call` or direct calls).
    ///
    /// The request field is the same shape as in `{code_call, Pid, Request}`.
    /// Unrecognised requests (including `{is_loaded, Mod}`) produce no reply,
    /// matching OTP's `code_server:handle_call/3` catch-all (code_server.erl:383-385).
    fn handle_gen_call(
        &mut self,
        envelope: GenCallEnvelope,
        node: &mut Node,
    ) -> Result<(), CodeHostError> {
        if let Some(reply) = self.dispatch_request(&envelope.request) {
            node.reply_gen_call(&envelope, reply)?;
        }
        Ok(())
    }

    /// Dispatch a single code-server request to the module table.
    ///
    /// Returns `Some(reply)` for recognised requests; `None` for unrecognised
    /// ones. OTP's `code_server:handle_call/3` returns `{noreply, S}` (no reply)
    /// for unrecognised calls (code_server.erl:383-385), so callers must not
    /// send when `None` is returned.
    ///
    /// Only `get_object_code` is served here. `code:is_loaded/1` is NOT a
    /// code_call op in OTP -- it is a direct ETS lookup
    /// (`code.erl:755` -> `code_server.erl:75-79`), so `{is_loaded, Mod}`
    /// has no `handle_call/3` clause and hits the catch-all. The host stays
    /// faithful: `is_loaded` over code_call or gen_call falls through to the
    /// no-reply path. Consumers query loaded status via `CodeHost::is_loaded`.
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
    /// Reference: `code_server.erl:75-79`.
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
    /// A code-call message was handled and a reply was sent.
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

/// Encode a `PathBuf` as an OTP charlist (list of codepoint integers).
///
/// OTP code_server returns `file:filename()` which over dist is a charlist.
/// Reference: `code_server.erl` / `code.erl`; file:filename() uses charlists
/// for legacy reasons. See `erly-code` `decode_charlist_path` for the
/// inverse decode.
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
