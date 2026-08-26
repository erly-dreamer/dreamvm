//! Higher-order `ssl:*` dispatch that remains live in both heap modes.

use std::collections::HashMap;

use crate::tls::ssl_filter_cipher_suites_2_ho;

/// Runtime dispatch table for higher-order `ssl:*` BIFs.
///
/// `ssl:filter_cipher_suites/2` takes filter closures that must be invoked per
/// suite component. Its body is generic over `P: BifProcess`, so it remains a
/// distinct process-aware pole rather than joining the stateless legacy table.
#[derive(Clone)]
pub struct SslHoBifTable {
    by_mfa: HashMap<(String, String, u32), usize>,
}

impl SslHoBifTable {
    /// Build the higher-order dispatch table.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(1);
        by_mfa.insert(
            ("ssl".to_string(), "filter_cipher_suites".to_string(), 2),
            0,
        );
        Self { by_mfa }
    }

    /// Look up a higher-order BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Iterate the exact higher-order MFA surface admitted by this table.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.by_mfa
            .keys()
            .map(|(module, function, arity)| (module.as_str(), function.as_str(), *arity))
    }

    /// Dispatch `ssl:filter_cipher_suites/2`.
    ///
    /// # Errors
    ///
    /// Returns the exception raised by the filter closure or BIF body.
    ///
    /// # Panics
    ///
    /// Panics when `idx` does not identify this table's entry.
    pub fn dispatch<P: dreamvm_bif_traits::BifProcess + ?Sized>(
        &self,
        idx: usize,
        process: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[dreamvm_term::Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        match idx {
            0 => ssl_filter_cipher_suites_2_ho(process, ctx, args),
            _ => panic!(
                "SslHoBifTable: index {} out of range (table has 1 entry)",
                idx
            ),
        }
    }
}

impl Default for SslHoBifTable {
    fn default() -> Self {
        Self::new()
    }
}
