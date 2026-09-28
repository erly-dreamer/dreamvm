//! Link-time identity of a canonical BIF declaration.

/// The identity and declaring package of one `#[bif]` function.
///
/// The macro emits a public `*_BIF` constant and submits the same value to
/// this inventory. Native NIF interception checks the constant against its
/// declared target without acquiring a second callback authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BifDeclaration {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Cargo package containing the declaration.
    pub native_impl: &'static str,
}

impl core::fmt::Display for BifDeclaration {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            formatter,
            "{}:{}/{}",
            self.module, self.function, self.arity
        )
    }
}

inventory::collect!(BifDeclaration);
