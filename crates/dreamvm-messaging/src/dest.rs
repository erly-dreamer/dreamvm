//! Destination forms used by native sends and calls.

use dreamvm_bif_traits::EnvOps;
use dreamvm_nif::Encode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{SelectedEncodeFailure, SelectedEncodeRecipe};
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
#[cfg_attr(
    not(feature = "term-heap-kernel-migration"),
    derive(Debug, Clone, PartialEq, Eq)
)]
#[cfg_attr(feature = "term-heap-kernel-migration", derive(Debug))]
pub enum Dest {
    /// A process id; resolves to itself.
    Pid(Pid),
    /// A purpose-bound process alias used by a received reply capability.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    Alias(dreamvm_term::Ref),
    /// A locally registered name (`erlang:whereis/1`).
    Name(Atom),
    /// A name registered on a specific node (`{Name, Node}`).
    NameOnNode(Atom, NodeName),
    /// A `global`-registered name. A global name may be any BEAM value.
    Global(
        #[cfg(not(feature = "term-heap-kernel-migration"))] OwnedTerm,
        #[cfg(feature = "term-heap-kernel-migration")] SelectedEncodeRecipe,
    ),
    /// A `{via, Module, Name}` destination: `Module:whereis_name(Name)`
    /// resolves it. `Name` may be any BEAM value.
    Via(
        Atom,
        #[cfg(not(feature = "term-heap-kernel-migration"))] OwnedTerm,
        #[cfg(feature = "term-heap-kernel-migration")] SelectedEncodeRecipe,
    ),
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl IntoDest for &Dest {
    #[inline]
    fn into_dest(self) -> Dest {
        self.clone()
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

/// Why an environment-side [`Dest`] lookup could not produce a pid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestError {
    /// A registered name resolved to nothing (`whereis` returned `undefined`).
    NotRegistered,
    /// The destination needs a runtime resolver such as `Node`.
    NeedsResolver,
}

impl std::fmt::Display for DestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRegistered => f.write_str("registered process name was not found"),
            Self::NeedsResolver => f.write_str("destination requires a runtime resolver"),
        }
    }
}

impl std::error::Error for DestError {}

impl Dest {
    /// Address a process through `global:whereis_name/1`.
    ///
    /// The name is encoded once into an owned BEAM value and may have any
    /// shape accepted by `global`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn global(name: impl Encode) -> Self {
        Self::Global(OwnedTerm::encode_owned(name))
    }

    /// Prepare a `global:whereis_name/1` name for destination-owned building.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn global<T: Encode>(name: T) -> Result<Self, SelectedEncodeFailure<T>> {
        SelectedEncodeRecipe::try_from_owned(name).map(Self::Global)
    }

    /// Address a process through `module:whereis_name/1`.
    ///
    /// The registry name is encoded once into an owned BEAM value and may
    /// have any shape accepted by the registry module.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn via(module: Atom, name: impl Encode) -> Self {
        Self::Via(module, OwnedTerm::encode_owned(name))
    }

    /// Prepare a `via` registry name for destination-owned building.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn via<T: Encode>(module: Atom, name: T) -> Result<Self, SelectedEncodeFailure<T>> {
        SelectedEncodeRecipe::try_from_owned(name).map(|name| Self::Via(module, name))
    }

    /// Resolve a directly addressable destination through the `Env` context.
    ///
    /// A [`Pid`](Dest::Pid) is returned unchanged, including a remote pid. A
    /// local [`Name`](Dest::Name) goes through `erlang:whereis/1`, and so does
    /// a [`NameOnNode`](Dest::NameOnNode) whose node is this node.
    /// A `NameOnNode` naming a peer, plus [`Global`](Dest::Global) and
    /// [`Via`](Dest::Via), require a runtime resolver and return
    /// [`DestError::NeedsResolver`] here.
    ///
    /// The generic accepts both a concrete environment and `&mut dyn EnvOps`.
    ///
    /// OTP source: `bif.c` `do_send`'s tuple branch takes
    /// `erts_whereis_name_to_id` when `erts_find_dist_entry(Node)` is
    /// `erts_this_dist_entry`, rather than framing a distribution message.
    ///
    /// # Errors
    ///
    /// Returns [`DestError::NotRegistered`] when a local name is not currently
    /// registered, and [`DestError::NeedsResolver`] for the destinations whose
    /// resolver lives in the runtime rather than the `Env` context.
    pub fn resolve<E: EnvOps + ?Sized>(&self, env: &mut E) -> Result<Pid, DestError> {
        match self {
            Dest::Pid(pid) => Ok(pid.clone()),
            #[cfg(feature = "term-heap-kernel-migration")]
            Dest::Alias(_) => Err(DestError::NeedsResolver),
            Dest::Name(name) => env.whereis(name).ok_or(DestError::NotRegistered),
            Dest::NameOnNode(name, node) if is_this_node(env, node) => {
                env.whereis(name).ok_or(DestError::NotRegistered)
            }
            Dest::NameOnNode(..) | Dest::Global(_) | Dest::Via(..) => Err(DestError::NeedsResolver),
        }
    }
}

/// Whether `node` names the node this process runs on.
///
/// The calling process's own pid carries the current node identity, which is
/// what `node()` reports -- including `nonode@nohost` before distribution
/// starts, where OTP also resolves `{Name, nonode@nohost}` locally.
fn is_this_node<E: EnvOps + ?Sized>(env: &mut E, node: &NodeName) -> bool {
    node.as_atom() == &env.self_pid().node_atom()
}
