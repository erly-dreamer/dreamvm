//! [`Dest`] / [`IntoDest`] -- the full OTP destination grammar, and its
//! context-provided resolution.

use dreamvm_bif_traits::EnvOps;
use dreamvm_term::OffHeapTerm;
use erly_symbols::{Atom, Pid};

/// The full OTP send/call destination grammar -- so idiomatic Elixir addressing
/// (a pid, a registered name, `{name, node}`, `{global, Name}`, a via-tuple)
/// reaches native processes and vice versa.
///
/// Resolution is CONTEXT-PROVIDED ([`Dest::resolve`]): a local pid/name
/// resolves directly; `{global, _}` / `{via, M, N}` resolve through the
/// resolver (`global:whereis_name/1` / `M:whereis_name/1`, exactly as OTP's
/// `gen` does). This grammar is NOT baked into the term-level `!` send path
/// (C6's finding: `!` does not resolve `{global,_}`/`{via,_,_}` -- doing so
/// would be a BEAM divergence; that is `gen`'s job).
///
/// `Clone` so a scatter caller ([`Node::multi_call`](../dreamvm_host_runtime/index.html))
/// can address the same dest it also returns in its result.
#[derive(Clone)]
pub enum Dest {
    /// A process id -- resolves to itself.
    Pid(Pid),
    /// A locally registered name (`erlang:whereis/1`).
    Name(Atom),
    /// A name registered on a specific node (`{Name, Node}`).
    NameOnNode(Atom, Atom),
    /// A `global`-registered name. A global name is any term, so it is carried
    /// owned off-heap (`global:whereis_name/1`).
    Global(OffHeapTerm),
    /// A `{via, Module, Name}` destination: `Module:whereis_name(Name)`
    /// resolves it. `Name` is any term, carried owned off-heap.
    Via(Atom, OffHeapTerm),
}

/// Convert a value into a [`Dest`]. Implemented for the unambiguous shapes
/// (`Pid`, `&Pid`, a registered name `Atom`, `{name, node}` as `(Atom, Atom)`,
/// and `Dest` itself); `{global, _}` and `{via, _, _}` are constructed
/// explicitly ([`Dest::Global`] / [`Dest::Via`]) -- there is no tuple-guessing.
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

impl IntoDest for (Atom, Atom) {
    #[inline]
    fn into_dest(self) -> Dest {
        Dest::NameOnNode(self.0, self.1)
    }
}

/// Why an environment-side [`Dest`] lookup could not produce a pid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestError {
    /// A registered name resolved to nothing (`whereis` returned `undefined`).
    NotRegistered,
    /// The destination needs the async resolver available through `Node`.
    NeedsResolver,
}

impl std::fmt::Display for DestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRegistered => f.write_str("registered process name was not found"),
            Self::NeedsResolver => f.write_str("destination requires the async resolver"),
        }
    }
}

impl std::error::Error for DestError {}

impl Dest {
    /// Resolve a directly addressable destination through the `Env` context.
    ///
    /// A [`Pid`](Dest::Pid) is returned unchanged, including a remote pid. A
    /// local [`Name`](Dest::Name) goes through `erlang:whereis/1`.
    /// [`NameOnNode`](Dest::NameOnNode), [`Global`](Dest::Global), and
    /// [`Via`](Dest::Via) require the async resolver and return
    /// [`DestError::NeedsResolver`] here.
    ///
    /// Generic over `E: EnvOps + ?Sized` for the same reason
    /// [`gen_call_send`](crate::gen_call_send) is: the one production
    /// `Env`-holder is a `#[bif(wants_env)]` body holding `&mut dyn EnvOps`.
    pub fn resolve<E: EnvOps + ?Sized>(&self, env: &mut E) -> Result<Pid, DestError> {
        match self {
            Dest::Pid(pid) => Ok(pid.clone()),
            Dest::Name(name) => env.whereis(name).ok_or(DestError::NotRegistered),
            Dest::NameOnNode(..) | Dest::Global(_) | Dest::Via(..) => Err(DestError::NeedsResolver),
        }
    }
}
