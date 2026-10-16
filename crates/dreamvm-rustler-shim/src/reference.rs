use crate::{Env, Error, Term};
use std::ops::Deref;

/// An environment-scoped BEAM reference term (Rustler's `Reference<'a>`).
///
/// This is the Rustler 0.37.4 wrapper shape: a copyable [`Term`] handle tied
/// to one normal call, dirty worker call, initialization callback, or resource
/// destructor/down callback. Use [`Env::make_ref`] in any of those admitted
/// environments, or decode an existing reference argument in any call. It
/// cannot escape the environment's arena.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct Reference<'a>(pub(crate) Term<'a>);

impl Reference<'_> {
    /// Return this reference represented in `env`.
    ///
    /// The destination lifetime is independent of the source lifetime,
    /// matching Rustler 0.37.4. DREAM supports only the checked same-arena
    /// rebrand described by [`Term::in_env`]; a different call or callback
    /// panics rather than rebinding the reference.
    #[inline]
    pub fn in_env<'b>(&self, env: Env<'b>) -> Reference<'b> {
        Reference(self.0.in_env(env))
    }
}

impl<'a> Deref for Reference<'a> {
    type Target = Term<'a>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> From<Reference<'a>> for Term<'a> {
    #[inline]
    fn from(reference: Reference<'a>) -> Self {
        reference.0
    }
}

impl<'a> TryFrom<Term<'a>> for Reference<'a> {
    type Error = Error;

    #[inline]
    fn try_from(term: Term<'a>) -> Result<Self, Self::Error> {
        if term.is_ref() {
            Ok(Reference(term))
        } else {
            Err(Error::BadArg)
        }
    }
}
