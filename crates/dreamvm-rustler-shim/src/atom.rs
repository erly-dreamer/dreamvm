use crate::{Decoder, Encoder, Env, Error, NifResult, Term};
use std::fmt;

/// A BEAM atom (Rustler's `Atom`).
///
/// Wraps the canonical, env-free [`erly_symbols::Atom`]. Decoding preserves
/// that identity; encoding first admits its name through the ordinary call's
/// VM atom table, so an accessor may be shared across VMs without bypassing
/// either VM's atom quota.
///
/// Rustler's `Atom` is `Copy` (a `NIF_TERM` handle); DREAM's atom identity is
/// an `Arc<str>`, so this newtype is `Clone`, not `Copy`. Source that moves an
/// atom into two positions needs a `.clone()`. The common case, calling an
/// `atoms!` accessor at each use site, is unaffected, since each call returns a
/// fresh value.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Atom(pub(crate) erly_symbols::Atom);

impl Atom {
    #[inline]
    pub(crate) fn from_name(name: &str) -> Result<Self, erly_symbols::AtomError> {
        erly_symbols::Atom::from_utf8(name.as_bytes()).map(Atom)
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Inspect `term` as an atom.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not an atom.
    #[inline]
    pub fn from_term(term: Term<'_>) -> NifResult<Self> {
        Decoder::decode(term)
    }

    /// Convert this atom to a term in `env`.
    ///
    /// The receiver matches Rustler's consuming signature. DREAM atoms are
    /// intentionally not `Copy`; clone the atom first when it is needed again.
    #[inline]
    pub fn to_term<'call>(self, env: Env<'call>) -> Term<'call> {
        self.encode(env)
    }

    /// Intern a Latin-1 atom in the VM owning this ordinary NIF call.
    ///
    /// More than 255 bytes is `BadArg`. Atom-table capacity exhaustion raises
    /// `system_limit`, preserving DREAM's typed runtime failure instead of
    /// aborting the VM.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `bytes` is longer than 255 bytes, and
    /// `Error::RaiseAtom("system_limit")` when the VM's atom table is full.
    pub fn from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Self> {
        if bytes.len() > 255 {
            return Err(Error::BadArg);
        }
        env.intern_atom_latin1(bytes)
            .map(Atom)
            .map_err(|()| Error::RaiseAtom("system_limit"))
    }

    /// Look up a Latin-1 atom without creating it.
    ///
    /// More than 255 bytes is `BadArg`; a valid absent name is `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `bytes` is longer than 255 bytes.
    pub fn try_from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Option<Self>> {
        if bytes.len() > 255 {
            return Err(Error::BadArg);
        }
        Ok(env.existing_atom_latin1(bytes).map(Atom))
    }

    /// Intern a Rust string using Rustler's Latin-1 atom contract.
    ///
    /// Every codepoint must fit in Latin-1 and the name may contain at most 255
    /// codepoints. This deliberately rejects a valid Unicode atom outside
    /// Latin-1 because upstream `Atom::from_str` uses `ERL_NIF_LATIN1`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `name` contains a codepoint outside
    /// Latin-1, or more than 255 codepoints; and (via [`Self::from_bytes`])
    /// `Error::RaiseAtom("system_limit")` when the VM's atom table is full.
    pub fn from_str(env: Env<'_>, name: &str) -> NifResult<Self> {
        if name.is_ascii() {
            return Self::from_bytes(env, name.as_bytes());
        }

        let mut latin1 = Vec::with_capacity(name.len().min(255));
        for ch in name.chars() {
            if latin1.len() == 255 || u32::from(ch) > u32::from(u8::MAX) {
                return Err(Error::BadArg);
            }
            latin1.push(ch as u8);
        }
        Self::from_bytes(env, &latin1)
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        erly_symbols::push_atom_name(&mut rendered, self.as_str());
        formatter.write_str(&rendered)
    }
}

impl PartialEq<Term<'_>> for Atom {
    #[inline]
    fn eq(&self, other: &Term<'_>) -> bool {
        {
            let selected = other.selected();
            selected.atom() == Some(&self.0)
        }
    }
}

/// Rustler's `atoms!` macro: generate cached atom accessors.
///
/// `atoms! { ok, error, custom = "custom.name" }` expands to `pub fn ok()`,
/// `pub fn error()`, `pub fn custom()`, each returning the interned [`Atom`].
/// Same shape as Rustler's macro (a shared `RustlerAtoms` cell plus per-atom
/// accessor), but interning is env-free, so no `OwnedEnv` is needed. Custom
/// expressions are evaluated once in declaration order during the shared
/// initialization. Names must fit Rustler's Latin-1 and 255-codepoint limits;
/// a failed initialization panics and the next access retries it.
#[macro_export]
macro_rules! atoms {
    {
        $(
            $( #[$attr:meta] )*
            $name:ident $( = $str:expr )?
        ),* $(,)?
    } => {
        #[allow(non_snake_case, dead_code)]
        struct RustlerAtoms {
            $( $name: $crate::Atom ),*
        }
        impl RustlerAtoms {
            fn get() -> &'static Self {
                use ::std::sync::OnceLock;
                static RUSTLER_ATOMS: OnceLock<RustlerAtoms> = OnceLock::new();
                RUSTLER_ATOMS.get_or_init(|| RustlerAtoms {
                    $( $name: $crate::atoms!(@make $name $( = $str )?) ),*
                })
            }
        }
        $(
            $( #[$attr] )*
            pub fn $name() -> $crate::Atom {
                RustlerAtoms::get().$name.clone()
            }
        )*
    };
    (@make $name:ident) => { $crate::atoms!(@make $name = ::core::stringify!($name)) };
    (@make $name:ident = $str:expr) => {{
        let name: &str = $str;
        $crate::__private::atom_from_name(name)
    }};
}
