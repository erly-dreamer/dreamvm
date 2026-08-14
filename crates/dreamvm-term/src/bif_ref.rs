//! BIF reference type and resolver trait used in IR operands.

/// A reference to a Built-In Function (BIF) by index into the BIF
/// registry built at VM startup.
///
/// The index is stable within a `dreamvm` instance but is re-resolved
/// on restart; it is an in-process dispatch handle, not a persistent
/// identifier.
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

    /// Resolve a BIF for the static-table fast path only (no process-BIF
    /// sentinels).
    ///
    /// IR lowering uses this to cache the resolution consulted by the
    /// interpreter's `call_ext` static-BIF path. A process BIF
    /// (spawn/send/monitor/...) resolves via the process-BIF table at dispatch
    /// time, so its sentinel [`BifRef`] MUST NOT be cached here: dispatching a
    /// sentinel through the static `BifFn` path panics. Returns `None` for
    /// process BIFs so the dispatch chain falls through to the process-BIF
    /// table as before.
    ///
    /// The default returns `None` (no cache), so non-`BifTable` resolvers used
    /// in tests disable the fast path rather than mis-cache. The canonical
    /// implementor (`dreamvm_bif_erlang::BifTable`) overrides it to call its
    /// static-only `lookup`.
    fn resolve_static_bif(
        &self,
        _module: &erly_symbols::Atom,
        _function: &erly_symbols::Atom,
        _arity: u32,
    ) -> Option<BifRef> {
        None
    }

    /// Resolve the native body for a loaded module's local `nif_start` stub.
    ///
    /// This is intentionally narrower than external MFA resolution. OTP may
    /// name a function in a module's `-nifs` attribute without exporting it;
    /// the loader must bind that local stub while `call_ext`, dynamic apply,
    /// and `function_exported/3` continue to observe `undef` or `false`.
    /// Implementors without private native rows inherit ordinary BIF lookup.
    fn resolve_nif_intercept(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<BifRef> {
        self.resolve_bif(module, function, arity)
    }

    /// Resolve a process-context BIF to its process-BIF table index.
    ///
    /// IR lowering uses this to cache direct `call_ext` and `call_ext_only`
    /// process-BIF targets. Static BIFs still
    /// use [`Self::resolve_static_bif`]; this method is only for BIFs whose
    /// bodies require the live caller process and `ProcessTable`.
    ///
    /// The default returns `None`, so non-runtime resolvers used in tests keep
    /// the existing runtime lookup path.
    fn resolve_process_bif_index(
        &self,
        _module: &erly_symbols::Atom,
        _function: &erly_symbols::Atom,
        _arity: u32,
    ) -> Option<u32> {
        None
    }
}

/// Resolves a VM-local [`BifRef`] back to its canonical MFA identity.
///
/// Persistent artifacts must never store a `BifRef`: its numeric index belongs
/// to one runtime's registry construction. Relocatable producers use this
/// inverse seam to write the stable `{module, function, arity}` identity and a
/// later VM resolves that MFA through [`BifResolver`].
pub trait BifSymbolizer {
    /// Return the canonical MFA for `bif`, or `None` when the handle is not a
    /// symbolizable entry in this registry.
    fn symbolize_bif(&self, bif: BifRef) -> Option<erly_symbols::Mfa>;
}
