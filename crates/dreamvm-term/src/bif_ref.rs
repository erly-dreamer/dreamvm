//! BIF reference type and resolver trait used in IR operands.

/// A reference to a Built-In Function (BIF) by index into the BIF
/// registry built at VM startup.
///
/// The index is stable within a `dreamvm` instance but is re-resolved
/// on restart; it is an in-process dispatch handle, not a persistent
/// identifier.
///
/// ## v0.1 shape
///
/// A static array index. The `#[bif]` macro-driven shape lands at v0.2
/// per ADR 0003; v0.1 BIFs are resolved by hand at startup in
/// `dreamvm-bif-erlang`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BifRef(
    /// Index into the BIF registry. Assigned at VM startup.
    pub u32,
);

impl BifRef {
    /// Construct a `BifRef` from a raw registry index.
    ///
    /// The index must be within the bounds of the BIF registry
    /// populated at startup. DREAM's code asserts this at dispatch
    /// time; constructing an out-of-bounds `BifRef` is not a
    /// memory-safety issue (there is no unsafe code here), but it
    /// will cause a dispatch-time panic.
    pub fn new(index: u32) -> Self {
        Self(index)
    }

    /// The raw registry index.
    pub fn index(self) -> u32 {
        self.0
    }
}

/// Resolves a BIF MFA triple to a [`BifRef`] index at IR-lowering time.
///
/// Defined here (layer 4) so that both `dreamvm-ir` (layer 6) and
/// `dreamvm-bif-erlang` (layer 6) can use it without either crate
/// depending on the other.
///
/// The canonical implementor is `dreamvm_bif_erlang::BifTable`. A test
/// implementation may hard-code a fixed set of MFAs.
pub trait BifResolver {
    /// Look up a BIF by `(module, function, arity)`.
    ///
    /// Returns `Some(BifRef)` if the MFA is registered, `None` if it is
    /// not a known BIF (in which case the caller should treat it as an
    /// external call or emit an error).
    fn resolve_bif(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<BifRef>;
}
