//! Destination forms used by native sends and calls.

use dreamvm_nif::{Encode, SelectedEncodeFailure, SelectedEncodeRecipe};
use dreamvm_term::Pid;
use erly_symbols::{Atom, NodeName};

/// An OTP process destination.
///
/// Pids and local names resolve directly. Global and `via` destinations require
/// a runtime that can call their BEAM resolver functions. The term-level `!`
/// operator does not resolve global or `via` names; that behavior belongs to
/// OTP's `gen` call path.
///
/// The type is cloneable so a multi-call can retain each destination alongside
/// its result.
#[derive(Debug)]
pub enum Dest {
    /// A process id; resolves to itself.
    Pid(Pid),
    /// A purpose-bound process alias used by a received reply capability.
    #[doc(hidden)]
    Alias(dreamvm_term::Ref),
    /// A locally registered name (`erlang:whereis/1`).
    Name(Atom),
    /// A name registered on a specific node (`{Name, Node}`).
    NameOnNode(Atom, NodeName),
    /// A `global`-registered name. A global name may be any BEAM value.
    Global(SelectedEncodeRecipe),
    /// A `{via, Module, Name}` destination: `Module:whereis_name(Name)`
    /// resolves it. `Name` may be any BEAM value.
    Via(Atom, SelectedEncodeRecipe),
}

/// Convert a value into a [`Dest`]. Implemented for the unambiguous shapes
/// (`Pid`, `Atom`, `(Atom, NodeName)`, and borrowed versions of those values or a
/// `Dest`). Construct `{global, _}` and `{via, _, _}` with [`Dest::global`]
/// and [`Dest::via`]; the conversion does not guess from tuple contents.
pub trait IntoDest {
    /// Produce the destination.
    fn into_dest(self) -> Dest;
}

impl IntoDest for Dest {
    #[inline]
    fn into_dest(self) -> Dest {
        self
    }
}

impl IntoDest for Pid {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::Pid(self)
    }
}

impl IntoDest for &Pid {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::Pid(self.clone())
    }
}

impl IntoDest for Atom {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::Name(self)
    }
}

impl IntoDest for &Atom {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::Name(self.clone())
    }
}

impl IntoDest for (Atom, NodeName) {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::NameOnNode(self.0, self.1)
    }
}

impl IntoDest for (&Atom, &NodeName) {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::NameOnNode(self.0.clone(), self.1.clone())
    }
}

impl Dest {
    /// Prepare a `global:whereis_name/1` name for destination-owned building.
    ///
    /// The name is prepared once as a destination-owned recipe and may have
    /// any shape accepted by `global`.
    ///
    /// # Errors
    ///
    /// Returns an encoding or recipe-preparation refusal with the original
    /// name and any already-created owned roles retained in the failure.
    pub fn global<T: Encode>(name: T) -> Result<Self, SelectedEncodeFailure<T>> {
        SelectedEncodeRecipe::try_from_owned(name).map(Self::Global)
    }

    /// Prepare a `via` registry name for destination-owned building.
    ///
    /// The registry name is prepared once as a destination-owned recipe and
    /// may have any shape accepted by the registry module.
    ///
    /// # Errors
    ///
    /// Returns an encoding or recipe-preparation refusal with the original
    /// name and any already-created owned roles retained in the failure.
    pub fn via<T: Encode>(module: Atom, name: T) -> Result<Self, SelectedEncodeFailure<T>> {
        SelectedEncodeRecipe::try_from_owned(name).map(|name| Self::Via(module, name))
    }
}
