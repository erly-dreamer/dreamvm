//! Compile-time authority for the legacy owning `Term` word contract.
//!
//! The type is present only when the internal `legacy-owning-term-abi`
//! feature is selected. Every generated-native entry feature forwards that
//! requirement, so Cargo feature unification makes all current JIT and
//! retained AOT entry paths converge on the conflict checks in `dreamvm-term`.

/// Build witness required by native code that consumes owning `Term` words.
///
/// This stateless compile-time capability is neither a runtime lock nor VM
/// lifetime authority. It is deliberately neither [`Copy`] nor [`Clone`]. A
/// native execution owner retains one witness and lends it to the raw entry
/// kernel. Safe lowering, AOT object emission, and artifact inspection do not
/// require it.
///
/// This temporary witness is deleted after RA-6 and every generated target use
/// the final non-owning term ABI. The type and constructor are absent unless
/// `legacy-owning-term-abi` is enabled. The term-heap migration feature is
/// mutually exclusive with that feature at this crate, where Cargo unifies
/// every dependency path.
///
/// A witness cannot be duplicated implicitly:
///
/// ```compile_fail
/// use dreamvm_term::LegacyOwningTermAbi;
///
/// let authority = LegacyOwningTermAbi::claim();
/// let moved = authority;
/// let _duplicate = authority;
/// # drop(moved);
/// ```
#[doc(hidden)]
#[derive(Debug)]
pub struct LegacyOwningTermAbi {
    _private: (),
}

impl LegacyOwningTermAbi {
    /// Claim the stateless witness for one legacy native-entry owner.
    ///
    /// Multiple owners may claim witnesses in a supported build. The
    /// capability proves build compatibility, while VM and code-generation
    /// lifetimes remain governed by their existing runtime authorities.
    #[must_use]
    pub const fn claim() -> Self {
        Self { _private: () }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn witness_is_zero_sized_and_needs_no_runtime_state() {
        assert_eq!(std::mem::size_of::<LegacyOwningTermAbi>(), 0);
        let authority = LegacyOwningTermAbi::claim();
        assert_eq!(
            format!("{authority:?}"),
            "LegacyOwningTermAbi { _private: () }"
        );
    }
}
