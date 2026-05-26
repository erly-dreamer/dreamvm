//! In-VM wrappers over `erly_symbols` identity types.
//!
//! Per ADR 0004, these wrappers carry any DREAM-specific data layout
//! needed internally while delegating identity semantics to the
//! canonical `erly-symbols` types. Equality, ordering, and hashing
//! are defined on the wrapped canonical value.
//!
//! Each wrapper is `#[repr(transparent)]` over its inner type because
//! the layouts match -- the wrappers add no extra fields in v0.1.
//! Future phantom-typed extensions (e.g. multi-tenant partitioning)
//! may change this; the repr attribute will be revisited then.

pub use erly_symbols::NodeName;

/// In-VM wrapper around `erly_symbols::Pid`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Pid`.
/// The wrapper exists so DREAM can evolve its internal pid layout
/// (e.g. a local-scheduler fast path) without forking the canonical
/// identity type (ADR 0004).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Pid(pub erly_symbols::Pid);

impl Pid {
    /// Construct an in-VM `Pid` from a canonical `erly_symbols::Pid`.
    pub fn new(inner: erly_symbols::Pid) -> Self {
        Self(inner)
    }

    /// The canonical pid.
    pub fn inner(&self) -> &erly_symbols::Pid {
        &self.0
    }

    /// Unwrap to the canonical pid.
    pub fn into_inner(self) -> erly_symbols::Pid {
        self.0
    }
}

impl From<erly_symbols::Pid> for Pid {
    fn from(p: erly_symbols::Pid) -> Self {
        Self(p)
    }
}

impl From<Pid> for erly_symbols::Pid {
    fn from(p: Pid) -> Self {
        p.0
    }
}

/// In-VM wrapper around `erly_symbols::Ref`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Ref`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Ref(pub erly_symbols::Ref);

impl Ref {
    /// Construct an in-VM `Ref` from a canonical `erly_symbols::Ref`.
    pub fn new(inner: erly_symbols::Ref) -> Self {
        Self(inner)
    }

    /// The canonical ref.
    pub fn inner(&self) -> &erly_symbols::Ref {
        &self.0
    }

    /// Unwrap to the canonical ref.
    pub fn into_inner(self) -> erly_symbols::Ref {
        self.0
    }
}

impl From<erly_symbols::Ref> for Ref {
    fn from(r: erly_symbols::Ref) -> Self {
        Self(r)
    }
}

impl From<Ref> for erly_symbols::Ref {
    fn from(r: Ref) -> Self {
        r.0
    }
}

/// In-VM wrapper around `erly_symbols::Port`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Port(pub erly_symbols::Port);

impl Port {
    /// Construct an in-VM `Port` from a canonical `erly_symbols::Port`.
    pub fn new(inner: erly_symbols::Port) -> Self {
        Self(inner)
    }

    /// The canonical port.
    pub fn inner(&self) -> &erly_symbols::Port {
        &self.0
    }

    /// Unwrap to the canonical port.
    pub fn into_inner(self) -> erly_symbols::Port {
        self.0
    }
}

impl From<erly_symbols::Port> for Port {
    fn from(p: erly_symbols::Port) -> Self {
        Self(p)
    }
}

impl From<Port> for erly_symbols::Port {
    fn from(p: Port) -> Self {
        p.0
    }
}
