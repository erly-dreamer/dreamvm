//! Destination atom resolution shared by owned-term, term-build, and
//! module-literal preparation.

use erly_symbols::Atom;

use crate::AtomIndex;

/// Destination-owned canonical atom resolution.
///
/// Preparation joins each canonical atom to the exact destination registry
/// before any heap mutation begins. Any `FnMut(Atom) -> Result<AtomIndex, E>`
/// closure is a resolver.
#[doc(hidden)]
pub trait AtomResolver {
    /// Destination resolution or admission failure.
    type Error;

    /// Join one canonical atom to the exact destination registry.
    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error>;
}

impl<Resolve: ?Sized, ResolveError> AtomResolver for Resolve
where
    Resolve: FnMut(Atom) -> Result<AtomIndex, ResolveError>,
{
    type Error = ResolveError;

    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error> {
        self(atom)
    }
}
