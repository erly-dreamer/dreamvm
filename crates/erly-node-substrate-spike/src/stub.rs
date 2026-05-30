//! A minimal foreign-scheduler `NodeSubstrate` impl -- the DREAM shape in
//! miniature.
//!
//! It does **no** real I/O. It keeps an in-memory process table (a pid
//! allocator counter and a name -> pid map) and records every outbound
//! operation (sends and gen_call replies) in a queue the test can assert on.
//! That is enough to prove the host called the substrate's ops; faithful
//! delivery is `erly-node-blocking`'s job, exercised elsewhere.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_substrate::{GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

/// The stub's typed error. Only name collisions can fail in this toy table.
#[derive(Debug)]
pub enum StubError {
    /// A name was already registered to another pid.
    NameAlreadyRegistered(Atom),
}

impl fmt::Display for StubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StubError::NameAlreadyRegistered(name) => {
                write!(f, "name already registered: {}", name.as_str())
            }
        }
    }
}

impl std::error::Error for StubError {}

/// A recorded outbound operation the host performed against the substrate.
#[derive(Debug, Clone)]
pub enum StubSubstrateOp {
    /// A `send` call.
    Send {
        /// Where it was sent (rendered as the pid / name).
        target: String,
        /// The message term.
        message: Term,
    },
    /// A `reply_gen_call` call.
    GenCallReply {
        /// The caller pid the reply was addressed to.
        to: Pid,
        /// The reply term.
        reply: Term,
    },
}

/// The shared, `Send + Sync` op log. Cloning shares the same queue, which is
/// also what backs [`StubReplyHandle`] (the ADR-0023 deferred-reply analogue).
#[derive(Clone, Default)]
pub struct StubReplyHandle {
    ops: Arc<Mutex<Vec<StubSubstrateOp>>>,
}

impl StubReplyHandle {
    fn record(&self, op: StubSubstrateOp) {
        self.ops.lock().expect("stub op log poisoned").push(op);
    }

    /// Snapshot the recorded ops.
    pub fn ops(&self) -> Vec<StubSubstrateOp> {
        self.ops.lock().expect("stub op log poisoned").clone()
    }
}

/// An in-memory foreign-scheduler substrate. Spawned pids have no real
/// mailbox; the unit type stands in for the opaque `Mailbox` handle since the
/// spike feeds synthetic events directly.
pub struct StubSubstrate {
    node: Atom,
    next_id: u32,
    names: HashMap<Atom, Pid>,
    log: StubReplyHandle,
}

impl StubSubstrate {
    /// Build a stub substrate hosting pids under `node`.
    pub fn new(node: &str) -> Self {
        Self {
            node: Atom::from_utf8(node.as_bytes()).expect("valid node atom"),
            next_id: 1,
            names: HashMap::new(),
            log: StubReplyHandle::default(),
        }
    }

    /// The recorded outbound operations, for test assertions.
    pub fn ops(&self) -> Vec<StubSubstrateOp> {
        self.log.ops()
    }

    fn alloc_pid(&mut self) -> Pid {
        let id = self.next_id;
        self.next_id += 1;
        Pid::new(self.node.clone(), id, 0, 1)
    }

    fn alloc_ref(&mut self) -> Ref {
        let id = self.next_id;
        self.next_id += 1;
        Ref::new(self.node.clone(), 1, &[id, 0, 0]).expect("valid ref")
    }

    fn render_target(target: &SendTarget) -> String {
        match target {
            SendTarget::LocalPid(p) | SendTarget::RemotePid(p) => format!("pid:{p:?}"),
            SendTarget::LocalName(n) => format!("name:{}", n.as_str()),
            SendTarget::RemoteName { node, name } => {
                format!("name:{}@{:?}", name.as_str(), node)
            }
            SendTarget::AliasRef { alias_ref, .. } => format!("alias:{alias_ref:?}"),
        }
    }
}

impl NodeSubstrate for StubSubstrate {
    type Mailbox = ();
    type ReplyHandle = StubReplyHandle;
    type Error = StubError;

    fn local_pid(&mut self) -> Pid {
        self.alloc_pid()
    }

    fn local_ref(&mut self) -> Ref {
        self.alloc_ref()
    }

    fn spawn_local(&mut self, _options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        Ok((self.alloc_pid(), ()))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        _options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if self.names.contains_key(&name) {
            return Err(StubError::NameAlreadyRegistered(name));
        }
        let pid = self.alloc_pid();
        self.names.insert(name, pid.clone());
        Ok((pid, ()))
    }

    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error> {
        self.log.record(StubSubstrateOp::Send {
            target: Self::render_target(&target),
            message,
        });
        Ok(())
    }

    fn monitor(&mut self, _from: Pid, _target: MonitorTarget) -> Result<Ref, Self::Error> {
        Ok(self.alloc_ref())
    }

    fn demonitor(&mut self, _from: Pid, _ref_: Ref) -> Result<(), Self::Error> {
        Ok(())
    }

    fn link(&mut self, _from: Pid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn unlink(&mut self, _from: Pid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn exit(&mut self, _to: Pid, _reason: Term) -> Result<(), Self::Error> {
        Ok(())
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        if self.names.contains_key(&name) {
            return Err(StubError::NameAlreadyRegistered(name));
        }
        self.names.insert(name, pid);
        Ok(())
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.names.remove(&name);
        Ok(())
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.names.get(name).cloned()
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error> {
        self.log.record(StubSubstrateOp::GenCallReply {
            to: envelope.from_pid.clone(),
            reply,
        });
        Ok(())
    }

    fn reply_handle(&self) -> Self::ReplyHandle {
        self.log.clone()
    }
}
