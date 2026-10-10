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
/// Complex names retain their original move-only recipe until resolution.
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

// Exact original destination vocabulary in source-free transfer custody.
enum DestTransfer {
    Pid(Pid),
    Alias(dreamvm_term::Ref),
    Name(Atom),
    NameOnNode(Atom, NodeName),
    Global(dreamvm_nif::SelectedEncodeRecipeTransfer),
    Via(Atom, dreamvm_nif::SelectedEncodeRecipeTransfer),
}
impl Dest {
    fn into_transfer(self) -> DestTransfer {
        match self {
            Self::Pid(value) => DestTransfer::Pid(value),
            Self::Alias(value) => DestTransfer::Alias(value),
            Self::Name(value) => DestTransfer::Name(value),
            Self::NameOnNode(name, node) => DestTransfer::NameOnNode(name, node),
            Self::Global(recipe) => DestTransfer::Global(recipe.into_transfer()),
            Self::Via(module, recipe) => DestTransfer::Via(module, recipe.into_transfer()),
        }
    }
}
impl DestTransfer {
    fn restore(self) -> Dest {
        match self {
            Self::Pid(value) => Dest::Pid(value),
            Self::Alias(value) => Dest::Alias(value),
            Self::Name(value) => Dest::Name(value),
            Self::NameOnNode(name, node) => Dest::NameOnNode(name, node),
            Self::Global(recipe) => Dest::Global(recipe.restore()),
            Self::Via(module, recipe) => Dest::Via(module, recipe.restore()),
        }
    }
}
/// Preadmitted empty transfer storage for original destinations.
#[doc(hidden)]
pub struct DestCohortForward(Vec<DestTransfer>);
/// Source-free original destinations, retaining their order and recipes.
#[doc(hidden)]
pub struct DestCohortTransfer(Vec<DestTransfer>);
/// Original empty destination allocation retained for source rollback.
#[doc(hidden)]
pub struct DestCohortInverse(Vec<Dest>);
impl DestCohortForward {
    /// Admit transfer storage without consuming an original destination.
    ///
    /// # Errors
    /// Returns allocation refusal with every original destination unchanged.
    #[doc(hidden)]
    pub fn prepare(original: &Vec<Dest>) -> Result<Self, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(original.capacity())?;
        Ok(Self(values))
    }
    /// Withdraw original destinations, retaining their emptied source vector.
    #[doc(hidden)]
    pub fn withdraw(self, mut original: Vec<Dest>) -> (DestCohortTransfer, DestCohortInverse) {
        let Self(mut values) = self;
        assert!(values.is_empty() && values.capacity() >= original.len());
        for destination in original.drain(..) {
            values.push(destination.into_transfer());
        }
        (DestCohortTransfer(values), DestCohortInverse(original))
    }
}
impl DestCohortTransfer {
    /// Admit empty destination storage before restoring an owning transaction.
    ///
    /// # Errors
    /// Returns allocation refusal with the entire transfer unchanged.
    #[doc(hidden)]
    pub fn prepare_restore(&self) -> Result<DestCohortInverse, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(self.0.capacity())?;
        Ok(DestCohortInverse(values))
    }
    /// Restore original variants and recipes into prepared or original storage.
    #[doc(hidden)]
    pub fn restore(self, storage: DestCohortInverse) -> Vec<Dest> {
        let DestCohortInverse(mut values) = storage;
        assert!(values.is_empty() && values.capacity() >= self.0.len());
        for destination in self.0 {
            values.push(destination.restore());
        }
        values
    }
}

#[cfg(test)]
mod transfer_tests {
    use super::*;

    #[test]
    fn destination_cohort_moves_global_via_and_refills_original_source_allocation() {
        let name = Atom::known("cohort_target");
        let module = Atom::known("cohort_registry");
        let mut original = Vec::with_capacity(7);
        original.push(Dest::Name(name.clone()));
        original.push(Dest::global(13_i64).unwrap_or_else(|_| panic!("integer global recipe")));
        original.push(
            Dest::via(module.clone(), 29_i64).unwrap_or_else(|_| panic!("integer via recipe")),
        );
        let original_pointer = original.as_ptr();
        let original_capacity = original.capacity();
        let forward = DestCohortForward::prepare(&original).unwrap();
        let (flight, inverse) = forward.withdraw(original);
        assert_eq!(inverse.0.as_ptr(), original_pointer);
        assert!(inverse.0.is_empty());
        let flight = std::thread::spawn(move || flight).join().unwrap();
        let restored = flight.restore(inverse);
        assert_eq!(restored.as_ptr(), original_pointer);
        assert_eq!(restored.capacity(), original_capacity);
        assert_eq!(restored.len(), 3);
        assert!(matches!(&restored[0], Dest::Name(actual) if actual == &name));
        assert!(matches!(&restored[1], Dest::Global(_)));
        assert!(matches!(&restored[2], Dest::Via(actual, _) if actual == &module));
    }
}
