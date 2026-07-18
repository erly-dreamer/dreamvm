//! Compile a supported subset of Rustler 0.37 NIF source into a DREAM
//! application executable.
//!
//! A `dreamvm build` native-crate entry with `rustler_shim = true` patches that
//! crate's `rustler` dependency to this package. Within the supported subset,
//! the same [`nif`] functions and [`init`] declaration can therefore compile
//! against upstream Rustler on stock BEAM and against this shim on DREAM. The
//! shim lowers those declarations to DREAM native-function registrations; it
//! does not load the crate's dynamic library.
//!
//! The smallest normal-call term pass-through keeps the same source on both
//! runtimes:
//!
//! ```no_run
//! fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
//!     let env = term.get_env();
//!     term.in_env(env)
//! }
//! ```
//!
//! Mark that function with `#[rustler::nif]` and bind the wrapper module with
//! `rustler::init!("Elixir.MyApp.Native")`, as in an ordinary Rustler crate.
//!
//! The current subset includes ordinary primitive, binary, string, vector,
//! tuple, big-integer, atom, local-pid, and reference arguments and returns;
//! a direct [`Term`] argument and return on normal calls; [`NifResult`];
//! `Normal`, `DirtyCpu`, and `DirtyIo` scheduling; and the first bounded
//! call-scoped [`Env`] operation,
//! [`schedule::consume_timeslice`]. Each shim type documents its own
//! representation and compatibility details. There is no blanket
//! representation equivalence between Rustler terms and DREAM terms.
//!
//! An unchanged Rustler dirty NIF has no cancellation parameter. On DREAM the
//! generated wrapper ignores DREAM's synthesized cancellation token, so the
//! body runs to completion just as it does on stock BEAM. A hand-written DREAM
//! dirty BIF can instead accept and cooperatively check a `CancelToken`.
//!
//! Rustler resources and `ResourceArc`, general `Env` term/message/reference
//! operations, and custom codecs and derives are not supported yet. They are
//! unfinished compatibility work, not permanently declined surfaces. The
//! presence of a normal-call term arena and the narrow timeslice capability
//! does not imply term construction, dirty/fallible term support, or other
//! `Env` verbs.
//!
//! DREAM does permanently decline the general C `erl_nif` ABI and dynamic
//! `.so` loading, handleless `OwnedEnv` and arbitrary-thread send patterns,
//! and retrofitting cooperative cancellation into unchanged Rustler dirty NIF
//! bodies. Those designs require a DREAM-native port or a different process
//! boundary.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::ops::Deref;

mod call_arena;
mod codec;

use call_arena::{CallScope, RootHandle};
use dreamvm_term::Term as RawTerm;

pub use codec::{Decoder, Encoder};
pub use dreamvm_rustler_macros::{init, nif};

/// A copyable handle to one BEAM term for the duration of a normal NIF call.
///
/// The handle points into a safe call-scoped root arena. It can be copied
/// freely inside the call, but its invariant lifetime and scheduler-local
/// backing prevent it from escaping or crossing threads. A direct `Term`
/// argument may be returned unchanged; the generated `#[nif]` wrapper moves
/// the selected owned root out only after the branded call scope has ended.
///
/// This first public increment supports direct `Term` arguments and a direct
/// `Term` return on normal NIFs, plus [`get_env`](Self::get_env) and the
/// same-call form of [`in_env`](Self::in_env). Dirty NIFs, fallible term
/// returns, dynamic inspection, and env-threaded custom codecs remain
/// unsupported.
pub struct Term<'call> {
    root: RootHandle<'call, RawTerm>,
    env: Env<'call>,
}

impl Copy for Term<'_> {}

impl Clone for Term<'_> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'call> Term<'call> {
    /// Return the normal-call environment that owns this term handle.
    #[inline]
    pub fn get_env(self) -> Env<'call> {
        self.env
    }

    /// Return this term associated with the same normal-call environment.
    ///
    /// Unlike upstream Rustler's broader method, this first increment accepts
    /// only the same invariant call lifetime. Copying terms between distinct
    /// environments remains unsupported until DREAM has a separately checked
    /// cross-environment ownership path.
    #[inline]
    pub fn in_env(&self, env: Env<'call>) -> Term<'call> {
        self.in_call_env(env)
    }

    /// Decode this term through Rustler's call-scoped codec contract.
    ///
    /// The traits and value implementations are available as an additive codec
    /// foundation. DREAM's generated `#[nif]` glue does not consume them yet;
    /// until that integration lands, custom implementations do not by
    /// themselves make a type usable in a NIF signature.
    #[inline]
    pub fn decode<T>(self) -> NifResult<T>
    where
        T: Decoder<'call>,
    {
        Decoder::decode(self)
    }

    #[inline]
    fn in_call_env<'other>(&self, env: Env<'other>) -> Term<'other> {
        let scope = env
            .scope
            .expect("rustler::Term is unavailable in a dirty environment");
        let root = scope
            .rebrand(self.root)
            .expect("rustler::Term::in_env requires the term's own call environment");
        Term { root, env }
    }

    #[inline]
    fn from_raw(env: Env<'call>, raw: RawTerm) -> Self {
        let scope = env
            .scope
            .expect("rustler::Term construction requires a normal call environment");
        Self {
            root: scope.root(raw),
            env,
        }
    }

    #[inline]
    fn raw(self) -> &'call RawTerm {
        self.root.get()
    }
}

/// The call-scoped Rustler environment accepted by supported `#[nif]` bodies.
///
/// This first increment is deliberately narrower than Rustler's general
/// environment surface: it carries only the live scheduling capability needed
/// by [`schedule::consume_timeslice`]. The `#[nif]` macro constructs it for the
/// duration of one call; application code cannot construct or retain one.
/// Term construction, messaging, and the other Rustler `Env` verbs remain
/// unsupported until their own call-arena designs land.
#[derive(Clone, Copy)]
pub struct Env<'call> {
    timeslice: &'call dyn TimesliceCapability,
    scope: Option<CallScope<'call, RawTerm>>,
    // Match Rustler's invariant call lifetime. In particular, safe code cannot
    // widen a short call capability into an environment that appears to live
    // longer.
    call_id: PhantomData<*mut &'call u8>,
}

impl<'other> PartialEq<Env<'other>> for Env<'_> {
    fn eq(&self, other: &Env<'other>) -> bool {
        match (self.scope, other.scope) {
            (Some(left), Some(right)) => left.same_call(right),
            (None, None) => std::ptr::eq(self.timeslice, other.timeslice),
            _ => false,
        }
    }
}

impl Eq for Env<'_> {}

impl Env<'_> {
    #[inline]
    fn consume_timeslice(self, percent: i32) -> bool {
        self.timeslice.consume_timeslice(percent)
    }
}

trait TimesliceCapability {
    fn consume_timeslice(&self, percent: i32) -> bool;
}

struct ProcessTimeslice<'ops> {
    ops: RefCell<&'ops mut dyn dreamvm_bif_traits::EnvOps>,
}

impl TimesliceCapability for ProcessTimeslice<'_> {
    #[inline]
    fn consume_timeslice(&self, percent: i32) -> bool {
        // OTP's release build clamps even though the documented contract says
        // 1..=100 (`erl_nif.c::enif_consume_timeslice`). CONTEXT_REDS is 4000,
        // hence exactly 40 reductions per percentage point.
        let reductions = 40 * percent.clamp(1, 100) as u32;
        let mut ops = self.ops.borrow_mut();
        ops.charge(reductions);
        ops.should_yield()
    }
}

struct DirtyTimeslice;

impl TimesliceCapability for DirtyTimeslice {
    #[inline]
    fn consume_timeslice(&self, _percent: i32) -> bool {
        // `enif_consume_timeslice` is a no-op on an OTP dirty scheduler.
        false
    }
}

fn with_term_call(
    capability: &dyn TimesliceCapability,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> RawTerm {
    let outcome = call_arena::with_call_scope_and::<_, RawTerm, _>(
        capability,
        |capability, scope, completion| {
            let env = Env {
                timeslice: capability,
                scope: Some(scope),
                call_id: PhantomData,
            };
            let returned = body(env);
            completion
                .promote(returned.root)
                .expect("generated Rustler glue selected more than one return root");
        },
    );
    outcome
        .promoted
        .expect("a direct-Term Rustler NIF must select one return root")
}

/// Rustler scheduling helpers supported by DREAM's call-scoped [`Env`].
pub mod schedule {
    use super::Env;

    /// Charge a percentage of the calling process's scheduling timeslice.
    ///
    /// Normal NIFs clamp `percent` to `1..=100`, charge 40 reductions per
    /// percentage point, and return whether the live call budget is exhausted.
    /// Like OTP, dirty NIFs treat this as a no-op and return `false`.
    #[inline]
    pub fn consume_timeslice(env: Env<'_>, percent: i32) -> bool {
        env.consume_timeslice(percent)
    }
}

/// An arbitrary-precision integer -- Rustler's `BigInt` (the `big_integer`
/// feature). Re-exported from `dreamvm-nif`, which already gives `num_bigint`
/// `Encode`/`Decode`, so a `BigInt` NIF argument or return works unchanged.
pub use dreamvm_nif::BigInt;

/// A local process identifier -- Rustler's `LocalPid`.
///
/// Wraps the canonical `erly_symbols::Pid` (which `dreamvm-nif` gives
/// `Encode`/`Decode`), so a pid argument or return flows through `#[bif]`.
/// `LocalPid::is_alive(env)` is an env verb and arrives with the `Env` work.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LocalPid(erly_symbols::Pid);

impl dreamvm_nif::Encode for LocalPid {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for LocalPid {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Pid::decode(term).map(LocalPid)
    }
}

/// A BEAM reference -- Rustler's `Reference`.
///
/// Wraps the canonical `erly_symbols::Ref` (which `dreamvm-nif` gives
/// `Encode`/`Decode`). `Env::make_ref` is an env verb and arrives with the
/// `Env` work.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Reference(erly_symbols::Ref);

impl dreamvm_nif::Encode for Reference {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for Reference {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Ref::decode(term).map(Reference)
    }
}

/// A borrowed BEAM binary -- Rustler's `Binary<'a>`.
///
/// Zero-copy: it aliases the argument term's byte backing, exactly like
/// `rustler::Binary`. The visible lifetime makes `#[bif]` decode it as a
/// borrowed argument (via [`DecodeRef`](dreamvm_nif::DecodeRef)), so the term's
/// storage is never copied. Derefs to `[u8]`, so `binary.iter()`,
/// `binary.len()`, indexing, and slice methods work unchanged.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Binary<'a>(&'a [u8]);

impl<'a> Binary<'a> {
    /// The underlying byte slice (aliasing the term backing).
    #[inline]
    pub fn as_slice(&self) -> &'a [u8] {
        self.0
    }

    /// A zero-copy sub-binary of `length` bytes at `offset` -- Rustler's
    /// `Binary::make_subbinary`. `badarg` when the range is out of bounds. On
    /// DREAM this is a subslice, aliasing the same backing, so no `Env` is
    /// needed (unlike stock BEAM's `enif_make_sub_binary`).
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Binary<'a>> {
        self.0
            .get(offset..offset.checked_add(length).ok_or(Error::BadArg)?)
            .map(Binary)
            .ok_or(Error::BadArg)
    }
}

impl Deref for Binary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.0
    }
}

impl<'term, 'borrow> dreamvm_nif::DecodeRef<'term> for Binary<'borrow>
where
    'term: 'borrow,
{
    #[inline]
    fn decode_ref(term: dreamvm_nif::TermRef<'term>) -> Result<Self, dreamvm_nif::ConvError> {
        <&[u8] as dreamvm_nif::DecodeRef<'term>>::decode_ref(term).map(Binary)
    }
}

/// An owned, mutable BEAM binary buffer -- Rustler's `OwnedBinary`.
///
/// Encodes as a BEAM binary. A `Vec<u8>` in DREAM's codec is a *list* of
/// integers, not a binary, so owned binary data must go through this type. It
/// is backed by an owned, growable buffer so the Rustler mutation surface
/// (`new` + zeroed alloc, `as_mut_slice`, `realloc`) works; the bytes become a
/// DREAM [`Bytes`](dreamvm_nif::Bytes) at encode time.
pub struct OwnedBinary(Vec<u8>);

impl OwnedBinary {
    /// Allocate a zero-filled owned binary of `size` bytes -- Rustler's
    /// `OwnedBinary::new`. `None` only on the (practically unreachable)
    /// allocation-request overflow, matching Rustler's fallible signature.
    #[inline]
    pub fn new(size: usize) -> Option<Self> {
        Some(OwnedBinary(vec![0_u8; size]))
    }

    /// Take ownership of `bytes` as a BEAM binary.
    #[inline]
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        OwnedBinary(bytes)
    }

    /// Copy a slice into an owned BEAM binary.
    #[inline]
    pub fn from_slice(bytes: &[u8]) -> Self {
        OwnedBinary(bytes.to_vec())
    }

    /// View the bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Mutable view of the bytes -- Rustler's `OwnedBinary::as_mut_slice`.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Resize the buffer (new bytes zero-filled) -- Rustler's
    /// `OwnedBinary::realloc`. Always succeeds on DREAM's owned buffer.
    #[inline]
    pub fn realloc(&mut self, size: usize) -> bool {
        self.0.resize(size, 0);
        true
    }

    /// Resize, always succeeding (an owned buffer never needs the copy
    /// fallback) -- Rustler's `OwnedBinary::realloc_or_copy`.
    #[inline]
    pub fn realloc_or_copy(&mut self, size: usize) {
        self.0.resize(size, 0);
    }
}

impl Deref for OwnedBinary {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl dreamvm_nif::Encode for OwnedBinary {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0.clone()).encode(builder);
    }

    #[inline]
    fn encode_owned(self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0).encode_owned(builder);
    }
}

/// A BEAM atom -- Rustler's `Atom`.
///
/// Wraps the canonical, env-free [`erly_symbols::Atom`], which `dreamvm-nif`
/// already gives `Encode`/`Decode`, so an atom-typed NIF argument or return
/// value flows through `#[bif]` unchanged.
///
/// Fidelity note: Rustler's `Atom` is `Copy` (a `NIF_TERM` handle); DREAM's
/// atom identity is an `Arc<str>`, so this newtype is `Clone`, not `Copy`.
/// Source that moves an atom into two positions needs a `.clone()`. The common
/// case -- calling an `atoms!` accessor at each use site -- is unaffected, since
/// each call returns a fresh value.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Atom(erly_symbols::Atom);

impl Atom {
    /// Intern an atom from a name, env-free.
    ///
    /// This is the DREAM-native constructor the `atoms!` macro uses. Rustler's
    /// env-taking `Atom::from_str(env, s)` / `from_bytes(env, b)` remain
    /// term-producing consumers of the call arena; receiving an `Env` is
    /// supported, but those constructors are not yet implemented.
    /// Fails for non-UTF-8 bytes or an atom past OTP's 255-char cap.
    #[inline]
    pub fn from_name(name: &str) -> Result<Self, erly_symbols::AtomError> {
        erly_symbols::Atom::from_utf8(name.as_bytes()).map(Atom)
    }

    /// The atom's text.
    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl dreamvm_nif::Encode for Atom {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for Atom {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Atom::decode(term).map(Atom)
    }
}

impl PartialEq<RawTerm> for Atom {
    fn eq(&self, other: &RawTerm) -> bool {
        matches!(other.view(), dreamvm_term::ReprView::Atom(a) if a.atom() == &self.0)
    }
}

/// Rustler's `atoms!` -- generate cached atom accessors.
///
/// `atoms! { ok, error, custom = "custom.name" }` expands to `pub fn ok()`,
/// `pub fn error()`, `pub fn custom()`, each returning the interned [`Atom`].
/// Same shape as Rustler's macro (a shared `RustlerAtoms` cell + per-atom
/// accessor), but interning is env-free, so no `OwnedEnv` is needed.
#[macro_export]
macro_rules! atoms {
    {
        $(
            $( #[$attr:meta] )*
            $name:ident $( = $str:expr )?
        ),* $(,)?
    } => {
        #[allow(non_snake_case)]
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
    (@make $name:ident = $str:expr) => {
        $crate::Atom::from_name($str).expect("rustler::atoms!: bad atom string")
    };
}

/// A NIF result -- Rustler's `NifResult<T> = Result<T, Error>`.
///
/// `#[bif]`'s error arm is `.into()`-converted, and [`Error`] implements
/// `From<Error> for Exception`, so a `NifResult` (or any `Result<T, E>` with
/// `E: Into<Exception>`) flows straight through the lowering.
pub type NifResult<T> = Result<T, Error>;

/// Rustler's `Error` -- the ways a NIF signals failure.
///
/// The **raise** variants map faithfully onto DREAM's
/// [`Exception`](dreamvm_error::Exception):
///
/// - `BadArg` -> `error:badarg`.
/// - `RaiseAtom(name)` -> raises the atom (`error:name`).
/// - `RaiseTerm(term)` -> raises the encoded term (`error:Term`).
///
/// The two **return** variants are returns in stock Rustler, not raises:
/// `Error::Atom(name)` makes the NIF *return* the bare atom, and `Error::Term(t)`
/// makes it *return* `{error, t}`.
///
/// `Error::Atom` is faithful through the `#[nif]` lowering: it folds the
/// `NifResult` before `#[bif]` sees it, so `Err(Error::Atom(s))` returns the
/// bare atom (see `dreamvm-rustler-macros`). This `From` impl is the *raise*
/// context -- `#[bif]`'s `.into()` for a `rustler::Error` that was NOT produced
/// through the `#[nif]` fold (e.g. a native `#[bif]` returning
/// `Result<T, rustler::Error>` directly, which has no return arm). There the
/// shim raises a **loud, self-labelled** `error:{rustler_shim_return_error,
/// Value}` rather than silently converting a return into a raise.
///
/// `Error::Term` is always loud here. The env-threaded `Encoder` value layer
/// exists, but this enum still carries DREAM's differently typed payload.
/// Faithful `{error, t}` return needs that payload retyped and encoded through
/// semantic normal-call `NifReturnable` glue with the live `Env` (see the
/// roadmap). A NIF that needs the convention today should return
/// `Ok({error, reason})` explicitly, which is byte-identical on both runtimes.
///
/// `RaiseTerm`/`Term` carry a boxed DREAM [`Encode`](dreamvm_nif::Encode) value
/// (env-free, builder-based) rather than Rustler's env-threaded `Encoder`; the
/// primitive/`String`/`Vec`/tuple/`Bytes` encoders all satisfy it.
pub enum Error {
    /// The NIF was called with the wrong number or type of arguments.
    BadArg,
    /// Return the atom `name` from the NIF (a return convention). See the type
    /// note: DREAM raises this loudly instead of returning it.
    Atom(&'static str),
    /// Raise the atom `name` as an exception.
    RaiseAtom(&'static str),
    /// Raise the encoded term as an exception.
    RaiseTerm(Box<dyn dreamvm_nif::Encode>),
    /// Return `{error, term}` from the NIF (a return convention). See the type
    /// note: DREAM raises this loudly instead of returning it.
    Term(Box<dyn dreamvm_nif::Encode>),
}

impl From<Error> for dreamvm_error::Exception {
    fn from(error: Error) -> Self {
        use dreamvm_error::Exception;
        let atom = |s: &str| {
            RawTerm::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("Error atom name"))
        };
        match error {
            Error::BadArg => Exception::badarg(),
            Error::RaiseAtom(name) => Exception::error(atom(name)),
            Error::RaiseTerm(term) => Exception::error(dreamvm_nif::encode_to_term(&*term)),
            // Return-shaped in Rustler; raised loudly here (see the type note).
            Error::Atom(name) => Exception::error(RawTerm::tuple(vec![
                atom("rustler_shim_return_error"),
                atom(name),
            ])),
            Error::Term(term) => Exception::error(RawTerm::tuple(vec![
                atom("rustler_shim_return_error"),
                RawTerm::tuple(vec![atom("error"), dreamvm_nif::encode_to_term(&*term)]),
            ])),
        }
    }
}

// Follow-up surface: the remaining `Env<'a>` verbs and call-arena consumers;
// env-threaded `Encoder`/`Decoder` traits for custom struct (de)coding; and the
// resource lifecycle. See the crate scope doc.

/// Hidden runtime re-exports the lowered `#[bif]` routes through.
///
/// A Rustler crate depends only on `rustler`, so `#[bif]`'s facade rewrite
/// cannot name DREAM's component crates directly; it rewrites generated paths
/// to `::rustler::__private::<alias>`. The alias set mirrors `dreamvm-native`'s
/// facade for the plain-BIF surface that `#[nif]` produces, plus the `bif`
/// attribute the `#[nif]` expansion references by path.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_bif_macro::bif;
    pub use dreamvm_bif_traits as bif_traits;
    // `init!` submits a `ModuleNifInterception` so the wrapper's `load_nif`
    // on-load commits; the shim reaches the registry so a rustler crate that
    // depends only on `rustler` still registers it.
    pub use dreamvm_code_server as code_server;
    pub use dreamvm_error as error;
    pub use dreamvm_nif as nif;
    // A dirty `#[bif]`'s generated body references
    // `::dreamvm_resources::cancel::CancelToken`; the facade rewrite routes it
    // here, and the `#[nif]` dirty wrapper names the synthesized token param
    // through this alias.
    pub use dreamvm_resources as resources;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
    pub use tokio;

    /// Run one normal Rustler NIF body with a fresh, non-escaping call-scoped
    /// environment over the interpreter's live `EnvOps` handle.
    #[doc(hidden)]
    #[inline]
    pub fn with_process_env<R>(
        ops: &mut dyn dreamvm_bif_traits::EnvOps,
        body: impl for<'call> FnOnce(super::Env<'call>) -> R,
    ) -> R {
        let capability = super::ProcessTimeslice {
            ops: std::cell::RefCell::new(ops),
        };
        super::call_arena::with_call_scope_and::<_, super::RawTerm, _>(
            &capability,
            |capability, scope, _| {
                body(super::Env {
                    timeslice: capability,
                    scope: Some(scope),
                    call_id: std::marker::PhantomData,
                })
            },
        )
        .body
    }

    /// Root one incoming raw DREAM term in `env`'s normal-call arena.
    ///
    /// Generated `#[nif]` glue owns this seam. The incoming term is cloned
    /// before it is moved into the arena. Production builds using DREAM's
    /// unsafe arena feature preserve shared backing for normal term graphs;
    /// the safe fallback may rebuild compound structures while retaining the
    /// same value semantics.
    #[doc(hidden)]
    #[inline]
    pub fn root_term<'call>(env: super::Env<'call>, raw: super::RawTerm) -> super::Term<'call> {
        let scope = env
            .scope
            .expect("rustler::Term arguments require a normal call environment");
        super::Term {
            root: scope.root(raw),
            env,
        }
    }

    /// Run one normal direct-Term NIF body and move its selected root out
    /// after the invariant call brand ends.
    #[doc(hidden)]
    #[inline]
    pub fn with_process_term_call(
        ops: &mut dyn dreamvm_bif_traits::EnvOps,
        body: impl for<'call> FnOnce(super::Env<'call>) -> super::Term<'call>,
    ) -> super::RawTerm {
        let capability = super::ProcessTimeslice {
            ops: std::cell::RefCell::new(ops),
        };
        super::with_term_call(&capability, body)
    }

    /// The exact exception raised when a Rustler NIF body or return fold
    /// panics. DREAM's outer `rust_panic` boundary remains a last-resort guard
    /// for bugs outside this Rustler-owned boundary.
    #[doc(hidden)]
    #[inline]
    pub fn nif_panicked_exception() -> dreamvm_error::Exception {
        let atom = erly_symbols::Atom::from_utf8(b"nif_panicked")
            .expect("the static nif_panicked atom is valid");
        dreamvm_error::Exception::error(super::RawTerm::atom(atom))
    }

    /// Construct the no-op dirty-scheduler environment inside the dirty worker
    /// and run one unchanged Rustler body to completion.
    #[doc(hidden)]
    #[inline]
    pub fn with_dirty_env<R>(body: impl for<'call> FnOnce(super::Env<'call>) -> R) -> R {
        let capability = super::DirtyTimeslice;
        body(super::Env {
            timeslice: &capability,
            scope: None,
            call_id: std::marker::PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_error::Exception;

    fn atom(s: &str) -> RawTerm {
        RawTerm::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    struct TestTimeslice;

    impl TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    #[test]
    fn badarg_maps_to_error_badarg() {
        let exc: Exception = Error::BadArg.into();
        assert_eq!(exc.value, atom("badarg"));
    }

    #[test]
    fn direct_term_call_rebrands_and_moves_the_selected_root_out() {
        let raw = RawTerm::binary(vec![1, 2, 3, 4]);
        let before = match raw.view() {
            dreamvm_term::ReprView::Binary(bytes) => bytes.as_ptr(),
            _ => unreachable!(),
        };

        let returned = with_term_call(&TestTimeslice, move |env| {
            let term = __private::root_term(env, raw);
            assert!(term.get_env() == env);
            let copied = term;
            copied.in_env(env)
        });

        let after = match returned.view() {
            dreamvm_term::ReprView::Binary(bytes) => bytes.as_ptr(),
            _ => unreachable!(),
        };
        assert_eq!(after, before);
    }

    #[test]
    fn raise_atom_raises_the_named_atom() {
        let exc: Exception = Error::RaiseAtom("boom").into();
        assert_eq!(exc.value, atom("boom"));
    }

    #[test]
    fn raise_term_raises_the_encoded_value() {
        let exc: Exception = Error::RaiseTerm(Box::new(42_i64)).into();
        assert_eq!(exc.value, dreamvm_nif::encode_to_term(&42_i64));
    }

    #[test]
    fn return_shaped_atom_raises_a_loud_labelled_error() {
        // Rustler *returns* the atom; DREAM cannot return from an Err arm, so it
        // raises a self-labelled error instead of diverging silently.
        let exc: Exception = Error::Atom("not_found").into();
        let expected = RawTerm::tuple(vec![atom("rustler_shim_return_error"), atom("not_found")]);
        assert_eq!(exc.value, expected);
    }

    #[test]
    fn return_shaped_term_wraps_the_error_tuple_loudly() {
        let exc: Exception = Error::Term(Box::new(7_i64)).into();
        let expected = RawTerm::tuple(vec![
            atom("rustler_shim_return_error"),
            RawTerm::tuple(vec![atom("error"), dreamvm_nif::encode_to_term(&7_i64)]),
        ]);
        assert_eq!(exc.value, expected);
    }

    #[test]
    fn atom_round_trips_through_the_codec() {
        let a = Atom::from_name("ready").unwrap();
        let term = atom("ready");
        assert_eq!(dreamvm_nif::encode_to_term(&a), term);
        let decoded =
            <Atom as dreamvm_nif::Decode>::decode(dreamvm_nif::TermRef::new(&term)).unwrap();
        assert_eq!(decoded, a);
    }

    #[test]
    fn atom_partial_eq_term() {
        let a = Atom::from_name("ready").unwrap();
        assert!(a == atom("ready"));
        assert!(a != atom("waiting"));
        assert!(a != RawTerm::int(1));
    }

    #[test]
    fn atom_rejects_invalid_names() {
        assert!(Atom::from_name(&"x".repeat(256)).is_err());
    }

    mod atoms_macro {
        crate::atoms! { ready, custom = "custom.name" }

        #[test]
        fn generates_named_env_free_accessors() {
            assert_eq!(ready().as_str(), "ready");
            assert_eq!(custom().as_str(), "custom.name");
            // Cached: repeated calls return equal atoms.
            assert_eq!(ready(), ready());
        }
    }

    #[test]
    fn make_subbinary_slices_or_badargs() {
        let binary = Binary(b"hello");
        assert_eq!(binary.make_subbinary(1, 3).ok().unwrap().as_slice(), b"ell");
        assert_eq!(
            binary.make_subbinary(0, 5).ok().unwrap().as_slice(),
            b"hello"
        );
        assert!(matches!(binary.make_subbinary(3, 5), Err(Error::BadArg)));
        assert!(matches!(
            binary.make_subbinary(usize::MAX, 1),
            Err(Error::BadArg)
        ));
    }

    #[test]
    fn owned_binary_allocates_mutates_and_reallocs() {
        let mut bin = OwnedBinary::new(3).unwrap();
        bin.as_mut_slice().copy_from_slice(&[1, 2, 3]);
        assert_eq!(bin.as_slice(), &[1, 2, 3]);
        assert!(bin.realloc(5));
        assert_eq!(bin.as_slice(), &[1, 2, 3, 0, 0]);
        // Encodes as a BEAM binary, not a list.
        assert_eq!(
            dreamvm_nif::encode_to_term(&bin),
            dreamvm_nif::encode_to_term(&dreamvm_nif::Bytes::from(vec![1, 2, 3, 0, 0])),
        );
    }

    #[test]
    fn bigint_round_trips_through_the_codec() {
        let value = BigInt::from(12_345_678_901_234_567_890_u128) * BigInt::from(1_000_000_u64);
        let term = dreamvm_nif::encode_to_term(&value);
        let decoded =
            <BigInt as dreamvm_nif::Decode>::decode(dreamvm_nif::TermRef::new(&term)).unwrap();
        assert_eq!(decoded, value);
    }
}
