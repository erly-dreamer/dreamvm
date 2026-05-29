//! [`CodeHost`]: responds to peer code-server queries on an async [`Node`].

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeEvent,
};
use erly_symbols::{Atom, Pid};

use crate::error::CodeHostError;
use crate::module_table::ModuleEntry;

// ---------------------------------------------------------------------------
// CodeHost
// ---------------------------------------------------------------------------

/// Handles inbound code-server queries on an async [`Node`].
///
/// `CodeHost` registers a local pid as `code_server` and handles incoming
/// queries against a consumer-supplied module table.
///
/// At v0.1 (Mode A), `erly-node-tokio` is initiator-only; inbound
/// gen_call messages from remote peers do not arrive. The host handles
/// `MailboxEvent::Message` terms with the internal `{code_call, Pid, Req}`
/// protocol, which is useful for local consumers and for future Mode B/C.
///
/// # Mode A limitation
///
/// `MailboxEvent::GenCall` is not present in the tokio mailbox at v0.1.
/// Mode B/C is required for remote `rpc:call`-style queries. See
/// `docs/crates/erly-code-host-tokio.md`.
///
/// # Drive loop integration
///
/// ```ignore
/// let modules = vec![ModuleEntry { .. }];
/// let mut code = CodeHost::with_node(&node, modules).await?;
///
/// loop {
///     let event = code.mailbox().recv().await.expect("mailbox alive");
///     code.handle_mailbox_event(event, &node).await?;
/// }
/// ```
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
/// `erly-node-tokio` (layer 7).
pub struct CodeHost {
    /// The local pid registered as `code_server`.
    pub(crate) self_pid: Pid,
    /// The mailbox for the registered pid.
    pub(crate) mailbox: AsyncMailbox,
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
    /// Allocates a local pid, subscribes an async mailbox, and registers the
    /// pid under the `code_server` atom. Returns `Err(AlreadyRegistered)` if
    /// `code_server` is already registered on the node.
    ///
    /// # Parameters
    ///
    /// - `node`: the async node to host the code server in.
    /// - `modules`: the module table. Duplicates are deduplicated by keeping
    ///   the last entry.
    pub async fn with_node(node: &Node, modules: Vec<ModuleEntry>) -> Result<Self, CodeHostError> {
        let code_server_atom = code_server_atom();
        let (self_pid, mailbox) = node
            .spawn_local(MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            })
            .await;

        node.register_name(code_server_atom, self_pid.clone())
            .await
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
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        &mut self.mailbox
    }

    /// Return the `code_server` pid.
    pub fn pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Process a single mailbox event.
    ///
    /// Handles `Message({code_call, Pid, Req})` -- internal protocol.
    /// All other event types are silently ignored.
    ///
    /// At v0.1 (Mode A), gen_call envelopes do not arrive; see scope doc.
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<Option<CodeHostEvent>, CodeHostError> {
        if let MailboxEvent::Message(term) = event
            && let Some(ev) = self.handle_code_call_message(term, node).await?
        {
            return Ok(Some(ev));
        }
        Ok(None)
    }

    /// Process `NodeEvent`s from the node's event stream.
    ///
    /// No-op for `CodeHost`; signals flow through the mailbox.
    pub async fn handle_node_events(
        &mut self,
        _events: &[NodeEvent],
        _node: &Node,
    ) -> Result<(), CodeHostError> {
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal handlers
    // -----------------------------------------------------------------------

    async fn handle_code_call_message(
        &mut self,
        term: Term,
        node: &Node,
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
            // Unrecognized request: OTP's code_server returns {noreply, S}
            // (handle_call(Other,_From,S) at code_server.erl:373-375).
            // No reply is sent; the caller receives nothing.
            return Ok(None);
        };

        // Reply: {code_server, Reply}
        let reply_term = Term::Tuple(vec![Term::Atom(code_server_atom()), reply]);
        let target = if caller_pid.node().as_str() == node.name().as_str() {
            erly_node_tokio::SendTarget::LocalPid(caller_pid.clone())
        } else {
            erly_node_tokio::SendTarget::RemotePid(caller_pid.clone())
        };
        node.send(target, reply_term).await?;
        Ok(Some(CodeHostEvent::Replied { caller: caller_pid }))
    }

    /// Dispatch a single code-server request to the module table.
    ///
    /// Returns `Some(reply)` for recognised requests; `None` for unrecognised
    /// ones. OTP's code_server answers unrecognised calls with `{noreply, S}`
    /// (code_server.erl:373-375), so callers must not send when `None` is
    /// returned.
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

        // Only `get_object_code` is served over the `{code_call, ...}`
        // protocol, matching OTP's `code_server:handle_call/3`
        // (code_server.erl:358-375): it has clauses for `get_object_code`,
        // `get_object_code_for_loading`, `stop`, and `finish_loading`, and a
        // catch-all that logs and returns `{noreply, S}` (no reply) for
        // everything else. `code:is_loaded/1` is NOT a code_call op -- it is a
        // direct ETS lookup (code.erl:755 -> code_server.erl:75-79), so a real
        // code_server would not reply to `{code_call, _, {is_loaded, Mod}}`.
        // We stay faithful: `is_loaded` over code_call falls through to the
        // no-reply path here. Consumers query loaded status via the direct
        // `CodeHost::is_loaded` method.
        match op.as_str() {
            "get_object_code" => Some(self.get_object_code(&module)),
            _ => None,
        }
    }

    /// `code:get_object_code(Module)` -- returns `{Module, Binary, Filename}` or `error`.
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

    /// `code:is_loaded(Module)` -- returns `{file, Filename}` or `false`.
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
