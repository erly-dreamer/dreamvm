#![forbid(unsafe_code)]

//! Where [`Node`] calls, sends, and casts go.
//!
//! A [`NodeDest`] names a process the way OTP's `gen_server:call/2` does: a
//! process handle, a locally registered name, `{Name, Node}`, `{global, Name}`,
//! or `{via, Module, Name}`. `global` and `via` resolve through
//! `Module:whereis_name/1` on each use, like `gen:call/4`.

use std::time::Duration;

use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, NodeName, Pid};

use crate::core_host::ProcessDest;
use crate::errors::{CallError, NodeDestError, ResolveError, SendError};
use crate::sdk::{Node, ProcessHandle, SupervisorHandle};

/// A call, send, or cast destination.
///
/// Destinations are equal when they name the same thing: the same process of
/// the same VM, or equal names, where a `global` or `via` name compares as
/// `=:=`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeDest(Repr);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Repr {
    Process(ProcessHandle),
    LocalName(Atom),
    NameOnNode(Atom, NodeName),
    Global(OwnedTerm),
    Via(Atom, OwnedTerm),
}

impl NodeDest {
    /// The process behind `handle`.
    #[must_use]
    pub const fn process(handle: ProcessHandle) -> Self {
        Self(Repr::Process(handle))
    }

    /// A locally registered name (`Name`).
    #[must_use]
    pub const fn local_name(name: Atom) -> Self {
        Self(Repr::LocalName(name))
    }

    /// A name registered on `node` (`{Name, Node}`).
    #[must_use]
    pub const fn name_on_node(name: Atom, node: NodeName) -> Self {
        Self(Repr::NameOnNode(name, node))
    }

    /// A `global` registry name (`{global, Name}`).
    #[must_use]
    pub const fn global(name: OwnedTerm) -> Self {
        Self(Repr::Global(name))
    }

    /// A name in a `via` registry module (`{via, Module, Name}`).
    #[must_use]
    pub const fn via(module: Atom, name: OwnedTerm) -> Self {
        Self(Repr::Via(module, name))
    }

    /// The process handle, for a process destination.
    #[must_use]
    pub const fn as_process(&self) -> Option<&ProcessHandle> {
        match &self.0 {
            Repr::Process(handle) => Some(handle),
            _ => None,
        }
    }

    /// The local name, for a locally registered destination.
    #[must_use]
    pub const fn as_local_name(&self) -> Option<&Atom> {
        match &self.0 {
            Repr::LocalName(name) => Some(name),
            _ => None,
        }
    }

    /// The registered name and node, for a `{Name, Node}` destination.
    #[must_use]
    pub const fn as_name_on_node(&self) -> Option<(&Atom, &NodeName)> {
        match &self.0 {
            Repr::NameOnNode(name, node) => Some((name, node)),
            _ => None,
        }
    }

    /// The `global` name, for a `{global, Name}` destination.
    #[must_use]
    pub const fn as_global(&self) -> Option<&OwnedTerm> {
        match &self.0 {
            Repr::Global(name) => Some(name),
            _ => None,
        }
    }

    /// The registry module and name, for a `{via, Module, Name}` destination.
    #[must_use]
    pub const fn as_via(&self) -> Option<(&Atom, &OwnedTerm)> {
        match &self.0 {
            Repr::Via(module, name) => Some((module, name)),
            _ => None,
        }
    }

    /// Resolves non-registry destinations (`Process`, `LocalName`, `NameOnNode`)
    /// synchronously without evaluating BEAM code; returns `None` for `global` / `via`.
    pub(crate) fn resolve_direct(&self, node: &Node) -> Option<Result<ProcessDest, DestError>> {
        match &self.0 {
            Repr::Process(handle) => {
                if std::sync::Arc::ptr_eq(&handle.node.core.inner, &node.core.inner) {
                    Some(Ok(ProcessDest::raw_pid(handle.core.raw_pid())))
                } else {
                    Some(Err(DestError::Destination(
                        NodeDestError::ForeignProcessHandle { pid: handle.pid() },
                    )))
                }
            }
            Repr::LocalName(name) => Some(Ok(ProcessDest::named(name.as_str().to_owned()))),
            Repr::NameOnNode(name, on) => {
                if on.as_atom() == &node.core.inner.node_atom {
                    Some(Ok(ProcessDest::named(name.as_str().to_owned())))
                } else {
                    Some(Err(DestError::Destination(
                        NodeDestError::RemoteUnsupported {
                            name: name.clone(),
                            node: on.clone(),
                        },
                    )))
                }
            }
            Repr::Global(_) | Repr::Via(_, _) => None,
        }
    }

    /// Resolves this destination for `node`, evaluating `whereis_name/1` for
    /// `global` and `via` within `timeout`.
    pub(crate) fn resolve(&self, node: &Node, timeout: Duration) -> Result<ProcessDest, DestError> {
        if let Some(direct) = self.resolve_direct(node) {
            return direct;
        }
        match &self.0 {
            Repr::Global(name) => whereis(node, &Atom::known("global"), name, timeout),
            Repr::Via(module, name) => whereis(node, module, name, timeout),
            _ => unreachable!("handled by resolve_direct"),
        }
    }

    /// Async twin of [`Self::resolve`], resolving `Process`, `LocalName`, and
    /// `NameOnNode` inline without blocking threads.
    pub(crate) async fn resolve_async(
        &self,
        node: &Node,
        timeout: Duration,
    ) -> Result<ProcessDest, DestError> {
        if let Some(direct) = self.resolve_direct(node) {
            return direct;
        }
        match &self.0 {
            Repr::Global(name) => whereis_async(node, &Atom::known("global"), name, timeout).await,
            Repr::Via(module, name) => whereis_async(node, module, name, timeout).await,
            _ => unreachable!("handled by resolve_direct"),
        }
    }
}

/// `Module:whereis_name(Name)`: the pid, or [`ResolveError::NotPid`].
fn whereis(
    node: &Node,
    module: &Atom,
    name: &OwnedTerm,
    timeout: Duration,
) -> Result<ProcessDest, DestError> {
    let returned: OwnedTerm = node
        .eval_blocking(
            module.as_str(),
            "whereis_name",
            std::slice::from_ref(name),
            timeout,
        )
        .map_err(|source| {
            DestError::Resolve(ResolveError::Eval {
                module: module.clone(),
                source,
            })
        })?;
    match returned.decode::<Pid>() {
        Ok(pid) => Ok(ProcessDest::pid(pid)),
        Err(_) => Err(DestError::Resolve(ResolveError::NotPid {
            module: module.clone(),
            returned,
        })),
    }
}

async fn whereis_async(
    node: &Node,
    module: &Atom,
    name: &OwnedTerm,
    timeout: Duration,
) -> Result<ProcessDest, DestError> {
    let returned: OwnedTerm = node
        .eval(module.as_str(), "whereis_name", vec![name.clone()], timeout)
        .await
        .map_err(|source| {
            DestError::Resolve(ResolveError::Eval {
                module: module.clone(),
                source,
            })
        })?;
    match returned.decode::<Pid>() {
        Ok(pid) => Ok(ProcessDest::pid(pid)),
        Err(_) => Err(DestError::Resolve(ResolveError::NotPid {
            module: module.clone(),
            returned,
        })),
    }
}

/// A destination failure, before it becomes a [`CallError`] or [`SendError`].
pub(crate) enum DestError {
    Resolve(ResolveError),
    Destination(NodeDestError),
}

impl From<DestError> for CallError {
    fn from(error: DestError) -> Self {
        match error {
            DestError::Resolve(e) => Self::Resolve(e),
            DestError::Destination(e) => Self::Destination(e),
        }
    }
}

impl From<DestError> for SendError {
    fn from(error: DestError) -> Self {
        match error {
            DestError::Resolve(e) => Self::Resolve(e),
            DestError::Destination(e) => Self::Destination(e),
        }
    }
}

/// Converts a value into a [`NodeDest`].
///
/// Only a `&str` can fail: a registered name longer than an atom allows is
/// refused with [`NodeDestError::InvalidName`], which `Node`'s send, cast and
/// call return as their `Destination` error.
///
/// Implemented for `ProcessHandle`, `Atom`, `&str`, `Pid`,
/// `(Atom, NodeName)`, and `NodeDest`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used as a process destination",
    label = "not a valid process destination",
    note = "use a `ProcessHandle`, `Atom` (registered name), `&str`, `Pid`, `(Atom, NodeName)`, or `NodeDest`"
)]
pub trait IntoNodeDest {
    /// The destination.
    ///
    /// # Errors
    ///
    /// Returns [`NodeDestError::InvalidName`] for a name that cannot be an atom.
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError>;
}

impl IntoNodeDest for NodeDest {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Ok(self)
    }
}

impl IntoNodeDest for ProcessHandle {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Ok(NodeDest::process(self))
    }
}

impl IntoNodeDest for SupervisorHandle {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Ok(NodeDest::process(self.process().clone()))
    }
}

impl IntoNodeDest for Atom {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Ok(NodeDest::local_name(self))
    }
}

/// A locally registered name.
impl IntoNodeDest for &str {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Atom::from_utf8(self.as_bytes())
            .map(NodeDest::local_name)
            .map_err(|_| NodeDestError::InvalidName {
                name: self.to_owned(),
            })
    }
}

impl IntoNodeDest for (Atom, NodeName) {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        Ok(NodeDest::name_on_node(self.0, self.1))
    }
}

impl<T: IntoNodeDest + Clone> IntoNodeDest for &T {
    fn into_node_dest(self) -> Result<NodeDest, NodeDestError> {
        self.clone().into_node_dest()
    }
}
