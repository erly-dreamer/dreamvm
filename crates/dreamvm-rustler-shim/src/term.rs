use crate::{
    CallTerm, Decoder, Env, Error, NifResult, OwnedBinary, Resource, RootHandle, SelectedCallTerm,
    document_codec,
};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// A copyable handle to one BEAM term for the duration of a NIF call.
///
/// The handle points into a safe call-scoped root arena. Its invariant
/// lifetime prevents it from escaping the call or crossing threads. A term
/// may be returned directly, through [`NifResult`], or through [`crate::Return`]; the
/// generated wrapper promotes one immutable document after the brand ends.
/// [`get_env`](Self::get_env) and [`in_env`](Self::in_env) support the same arena.
///
/// Scalar, tuple, list, map, whole-binary, and iodata codecs and helpers use
/// immutable semantic documents. Dynamic predicates, exact comparison, Rust
/// [`Hash`], and [`hash_internal`](Self::hash_internal) are available in every
/// supported call arena. Resource references retain their exact registered
/// generation; decoding requires its resource lease. Dirty workers receive
/// detached arguments and construct their own arena. Arena handles never
/// cross threads, and copying into an independently owned environment is
/// unsupported.
///
/// [`to_binary`](Self::to_binary), [`hash_phash2`](Self::hash_phash2), and checked
/// subbinary construction operate on that same immutable document.
///
/// Equality is exact BEAM equality. Ordering adds an exact tie-breaker where
/// Rustler's coercing comparison treats integer `1` and float `1.0` as equal,
/// preserving Rust's `Eq`/`Ord` contract. `Debug` is a DREAM diagnostic rather
/// than ERTS printed-term syntax. Internal hashes are implementation values,
/// unsuitable for persistence or comparisons with another runtime.
pub struct Term<'call> {
    pub(crate) root: RootHandle<'call, CallTerm>,
    env: Env<'call>,
}

// Rustler's raw `(NIF_TERM, Env)` handle is `RefUnwindSafe`, and its blanket
// NifReturnable contract exposes that bound. DREAM's handle points into an
// append-only OnceLock arena: a shared Term cannot mutate or invalidate an
// initialized root, and the entire arena is discarded after an unwind. The
// explicit marker preserves the observable Rustler bound without claiming the
// mutable Env capability itself is generally unwind-safe.
impl std::panic::RefUnwindSafe for Term<'_> {}

impl Copy for Term<'_> {}

impl Clone for Term<'_> {
    fn clone(&self) -> Self {
        *self
    }
}

impl fmt::Debug for Term<'_> {
    #[inline]
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.root.get(), formatter)
    }
}

impl PartialEq for Term<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.root.get() == other.root.get()
    }
}

impl Eq for Term<'_> {}

impl PartialOrd for Term<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Term<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.root.get().cmp(other.root.get())
    }
}

impl Hash for Term<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash_internal(0));
    }
}

impl<'call> Term<'call> {
    /// Return the call environment that owns this term handle.
    #[inline]
    pub fn get_env(self) -> Env<'call> {
        self.env
    }

    /// Return this term associated with `env`.
    ///
    /// The destination lifetime is independent of the source lifetime, matching
    /// Rustler 0.37.4 and allowing generic helpers to compile unchanged. DREAM
    /// creates one environment for each supported NIF or resource callback, so
    /// both handles must still name that same arena. This is a checked lifetime
    /// rebrand, not a copy into independently owned storage.
    ///
    /// ```
    /// fn rebrand<'source, 'destination>(
    ///     term: &rustler::Term<'source>,
    ///     env: rustler::Env<'destination>,
    /// ) -> rustler::Term<'destination> {
    ///     term.in_env(env)
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `env` belongs to a different NIF or resource-callback arena.
    /// Rustler reaches its distinct-environment copy branch through
    /// process-independent environments such as `OwnedEnv`; DREAM permanently
    /// declines that handleless ownership model. Retain cross-context values
    /// with DREAM-native owned terms and explicit VM or process handles.
    #[inline]
    pub fn in_env<'to>(&self, env: Env<'to>) -> Term<'to> {
        self.in_call_env(env)
    }

    /// Decode this term through Rustler's call-scoped codec contract.
    ///
    /// Generated normal and dirty `#[nif]` glue uses this same trait contract
    /// for every argument, so application-defined codecs compose with the
    /// built-in value implementations.
    ///
    /// # Errors
    ///
    /// Returns whatever `T`'s [`Decoder::decode`] returns for this term;
    /// the built-in implementations return `Error::BadArg` when the term's
    /// runtime shape does not match `T`.
    #[inline]
    pub fn decode<T>(self) -> NifResult<T>
    where
        T: Decoder<'call>,
    {
        Decoder::decode(self)
    }

    /// Borrow a registered resource value carried by this term.
    ///
    /// The borrow remains valid for this normal NIF call because the call arena
    /// roots the term and therefore retains its erased resource owner. A term
    /// from another VM, module generation, or registered Rust type returns
    /// `None`. A selected resource reference retains the same exact allocation
    /// in its source-free call document. Non-resource selected values return
    /// `None` without entering the retired raw-term projection.
    #[inline]
    pub fn try_get_resource<T: Resource>(&self) -> Option<&'call T> {
        crate::resource::borrow_resource(*self)
    }

    /// Return this atom term's Unicode string representation.
    ///
    /// Atom identities are stored canonically as UTF-8 even when they were
    /// created through Rustler's Latin-1 constructors. A non-atom term is
    /// [`Error::BadArg`], matching Rustler 0.37.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when this term is not an atom.
    pub fn atom_to_string(&self) -> NifResult<String> {
        self.root
            .get()
            .atom()
            .map(|atom| atom.as_str().to_owned())
            .ok_or(Error::BadArg)
    }

    /// Serialize this term into an independently owned Erlang external-format binary.
    ///
    /// # Panics
    ///
    /// Panics if serialization storage cannot be allocated, matching the
    /// infallible Rustler method signature.
    #[inline]
    pub fn to_binary(self) -> OwnedBinary {
        OwnedBinary(
            document_codec::encode_document(self.selected())
                .expect("Rustler term serialization failed"),
        )
    }

    /// Hash this term using the VM-local Rustler hash contract.
    ///
    /// Equal terms and equal salts produce the same value throughout one
    /// DREAM VM. Like ERTS's internal hash, the numeric result is deliberately
    /// not a cross-runtime, cross-version, or persistence format. Rust's
    /// [`Hash`] implementation writes `hash_internal(0)` as one `u32` to the
    /// supplied [`Hasher`], matching Rustler's call shape.
    #[inline]
    pub fn hash_internal(&self, salt: u32) -> u32 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write_u32(salt);
        self.selected().hash(&mut hasher);
        hasher.finish() as u32
    }

    /// Compute the portable 27-bit `erlang:phash2/1` value.
    ///
    /// # Panics
    ///
    /// Panics if portable-hash traversal storage cannot be allocated.
    #[inline]
    pub fn hash_phash2(&self) -> u32 {
        document_codec::phash2_document(self.selected())
            .expect("Rustler portable term hashing failed")
    }

    #[inline]
    pub(crate) fn in_call_env<'other>(&self, env: Env<'other>) -> Term<'other> {
        let scope = env
            .scope
            .expect("rustler::Term requires a NIF call or initialization arena");
        let root = scope
            .rebrand(self.root)
            .expect("rustler::Term::in_env requires the term's own call environment");
        Term { root, env }
    }

    #[inline]
    pub(crate) fn from_selected(env: Env<'call>, selected: Arc<SelectedCallTerm>) -> Self {
        let scope = env
            .scope
            .expect("rustler::Term construction requires a NIF call or initialization arena");
        Self {
            root: scope.root(selected),
            env,
        }
    }

    /// Retain an exact-VM recovered magic payload in this call's existing arena.
    /// Ordinary, expired, foreign, and unrelated references remain ordinary.
    pub(crate) fn retained_magic_payload(self) -> Option<&'call dreamvm_term::MagicPayload> {
        let document = self.selected();
        if let SelectedCallTerm::MagicReference { payload, .. } = document.as_ref() {
            return Some(payload);
        }
        let identity = document.reference()?.clone();
        let capability = dreamvm_resources::current_loaded_resource_call()?;
        let payload = capability
            .identity_domain()
            .recover_magic_reference(&identity)?;
        let retained = Self::from_selected(
            self.env,
            Arc::new(SelectedCallTerm::MagicReference { identity, payload }),
        );
        let SelectedCallTerm::MagicReference { payload, .. } = retained.selected().as_ref() else {
            unreachable!("the exact recovered payload was rooted as a magic reference")
        };
        Some(payload)
    }

    #[inline]
    pub(crate) fn selected(self) -> &'call Arc<SelectedCallTerm> {
        self.root.get()
    }
}
