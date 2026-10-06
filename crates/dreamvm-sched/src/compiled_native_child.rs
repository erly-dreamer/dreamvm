//! Selected compiled Rust child factory capability.
//!
//! Factories prepare the existing C3 child plan. They never own process
//! admission, a second child handshake, or an interpreter word lender.

use crate::{ActiveChildReceipt, ChildPlan, ChildReadyError, ChildSpawnError};
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;
use std::{future::Future, pin::Pin};

/// Failure after a compiled factory accepted its semantic initialization input.
#[doc(hidden)]
pub enum SelectedNativeChildFailure {
    /// The service rejects initialization with this exact detached reason.
    Reason(OwnedTerm),
    /// Initialization cannot complete because its existing receiver closed.
    Interrupted,
    /// Initialization loses its original acknowledgement or cleanup source.
    InitializationInterrupted(&'static str),
    /// The service's configured initialization deadline expires.
    Timeout(std::time::Duration),
    /// A compiled service constructor panics.
    FactoryPanicked(String),
    /// The existing child admission refuses the request.
    Admission(ChildSpawnError),
    /// The existing activation or ready terminal refuses the child.
    Ready(ChildReadyError),
}

/// Factory refusal retaining the exact canonical argument graph.
#[doc(hidden)]
pub struct SelectedNativeChildFactoryRefusal {
    /// The original initialization arguments, still owned by this refusal.
    pub arguments: OwnedTerm,
    /// Semantic refusal class.
    pub kind: SelectedNativeChildFactoryRefusalKind,
}

/// Semantic qualification failure before child planning.
#[doc(hidden)]
pub enum SelectedNativeChildFactoryRefusalKind {
    /// No compiled factory is registered under the requested type.
    UnknownType {
        /// Canonical registered type atoms in the original inventory order.
        known: Vec<Atom>,
    },
    /// This factory rejects the supplied initialization argument shape.
    Badarg,
    /// Temporary decoder or plan preparation storage is unavailable.
    Storage,
}

/// Existing initialization continuation, retaining the active cleanup receipt.
#[doc(hidden)]
pub type SelectedNativeChildInitialization = Box<
    dyn FnOnce(
            ActiveChildReceipt,
        ) -> Pin<
            Box<dyn Future<Output = Result<ActiveChildReceipt, SelectedNativeChildFailure>> + Send>,
        > + Send,
>;

/// One existing C3 child plan and its service initialization continuation.
#[doc(hidden)]
pub struct SelectedNativeChildPlan {
    /// The sole child builder and runtime admission input.
    pub plan: ChildPlan,
    /// Consumes the existing receipt, returning it only after initialization.
    pub initialize: SelectedNativeChildInitialization,
}

/// VM-installed compiled Rust factory resolver.
///
/// Called outside interpreter, resident, and process owner loans. The input
/// retains resources, funs, and all other canonical graph families until the
/// selected factory decodes or accepts them. This capability does not compile
/// code or provide a callback with raw resident term access.
#[doc(hidden)]
pub trait SelectedNativeChildFactories: Send + Sync {
    /// Original VM runtime used only for offlease factory and initialization work.
    fn runtime(&self) -> tokio::runtime::Handle;
    /// Preserve service-specific admission reasons in their canonical term owner.
    fn classify_admission(&self, error: ChildSpawnError) -> SelectedNativeChildFailure {
        SelectedNativeChildFailure::Admission(error)
    }
    /// Prepare one consuming plan, or return its exact arguments on refusal.
    fn prepare(
        &self,
        type_name: &Atom,
        name: Atom,
        arguments: OwnedTerm,
    ) -> Result<SelectedNativeChildPlan, SelectedNativeChildFactoryRefusal>;
}
