//! Convert Rust values to and from BEAM terms with a typed, derive-driven
//! codec.
//!
//! Most application code reaches this surface through the `dreamvm-native` SDK
//! facade. Lower-level DREAM components that cannot depend on the facade use
//! this crate directly.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use dreamvm_nif::{Decode, Encode, OwnedTerm};
//!
//! /// Sent across the boundary as the map `#{x => _, y => _}`.
//! #[derive(Encode, Decode)]
//! struct Point {
//!     x: i64,
//!     y: i64,
//! }
//!
//! #[cfg(not(feature = "term-heap-kernel-migration"))]
//! {
//!     let term = OwnedTerm::encode(&Point { x: 1, y: 2 });
//!     let back: Point = term.decode()?;
//!     assert_eq!((back.x, back.y), (1, 2));
//! }
//! #[cfg(feature = "term-heap-kernel-migration")]
//! {
//!     let recipe = dreamvm_nif::SelectedEncodeRecipe::try_from_owned(Point { x: 1, y: 2 });
//!     assert!(recipe.is_ok());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## From Rust to BEAM and back
//!
//! In BEAM, a NIF is a native function callable from Erlang, Elixir, or Gleam
//! code, and every value on the wire is a *term*: integers, floats, atoms,
//! binaries, lists, tuples, maps, pids, and references. This crate gives Rust a
//! typed view of those terms. `TermRef` is a borrowed, non-`Send` view whose
//! lifetime belongs to the call slot, received message, or [`OwnedTerm`] that
//! keeps the backing storage alive. [`OwnedTerm`] is the detached, thread-safe
//! form for values that must cross a suspend or a thread boundary.
//!
//! Three default conversion traits cover the two directions:
//!
//! - [`Decode`] produces an owned Rust value from a `TermRef`.
//! - `DecodeRef` borrows `&str` or `&[u8]` from the term backing without
//!   copying.
//! - [`Encode`] writes a Rust value through the opaque `TermBuilder` sink.
//!
//! The selected term-kernel composition keeps [`Encode`] and [`Decode`] but
//! replaces the borrowed view with a bounded owning boundary.
//! `SelectedEncodeRecipe` is a destination-neutral build plan plus canonical
//! owned roles. `OwnedDecodeSession<T>` retains the exact `OwnedTerm` and
//! returns it on every capacity or failure terminal. `DecodeRef` and
//! `TermRef` are not part of that selected surface.
//!
//! With the default `derive` feature, `#[derive(Decode, DecodeRef, Encode)]`
//! generates the codec for structs and enums. A borrow never outlives its
//! backing: slot-backed data must be decoded or detached before suspension, and
//! message-backed data stays valid while the received message owns it.
//!
//! ## Main entry points
//!
//! - `TermRef`: default-only borrowed, `Copy` view of a term.
//! - [`OwnedTerm`]: owning, thread-safe term.
//! - [`Decode`] / `DecodeRef` / [`Encode`]: the conversion traits.
//! - `Bytes` / `ByteList` / `IoData`: owned binary and byte-list codecs.
//! - [`Resource`]: typed native resource handle.
//! - `imports` (`#[beam_module]`): typed calls into BEAM modules.
//! - `app_env` (`#[app_env]`): default-composition typed application
//!   environment reads. The selected term kernel does not expose this module.
//!
//! ## Related crates
//!
//! - `dreamvm-nif-derive`: the proc-macros behind `#[derive(...)]`,
//!   `#[beam_module]`, and the default-only `#[app_env]`.
//! - `dreamvm-resources`: the [`Resource`] handle and resource-owner runtime.
//! - `dreamvm-native`: the public SDK facade most applications depend on.
//!
//! ## Runtime stance
//!
//! The codec is pure apart from term construction. The default composition
//! installs through the VM's scoped builder. The selected composition seals a
//! destination-owned recipe and leaves installation to the scheduler that
//! owns the exact destination term scope. This crate does not depend on the
//! scheduler, process table, or host runtime. The default `derive` feature
//! pulls in the proc-macros; disable it to keep only the hand-written scalar
//! codec.
//!
//! ## Atom safety
//!
//! Decoding never interns atoms from input. Field names and enum tags are fixed
//! by the Rust type, and incoming atoms are compared by their existing
//! identity, so an unknown tag returns a conversion error rather than growing
//! the atom table.
//!
//! ## Binary and container shapes
//!
//! `Vec<T>` is a proper list, tuples retain their arity, `Option<T>` uses the
//! atom `nil`, and default `HashMap`/`BTreeMap` codecs are maps. Binary data
//! uses `Bytes` or borrowed `&[u8]`; `ByteList` makes a byte-integer list
//! explicit in typed boundary signatures. A derived field containing
//! `Vec<u8>` requires `#[term(byte_list)]` to make that choice explicit.
//! [`BigInt`] handles
//! arbitrary-precision integers and `IoData` flattens iodata while decoding.

extern crate self as dreamvm_nif;

/// Select the generated codec implementation owned by this crate's backend.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_nif_codec_boundary {
    (default { $($default:tt)* } selected { $($selected:tt)* }) => {
        $($default)*
    };
}

/// Select the generated codec implementation owned by this crate's backend.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_nif_codec_boundary {
    (default { $($default:tt)* } selected { $($selected:tt)* }) => {
        $($selected)*
    };
}

#[cfg(feature = "term-heap-kernel-migration")]
mod selected;
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected::*;
#[cfg(all(feature = "term-heap-kernel-migration", feature = "derive"))]
pub use dreamvm_nif_derive::{Decode, Encode, Inspect};
/// Trait-only selected codec path for facades that provide their own derive
/// macros without changing the underlying codec trait identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub mod selected_traits {
    pub use crate::selected::{Decode, Encode};
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[path = "app_env.rs"]
pub mod app_env;
#[path = "imports.rs"]
pub mod imports;
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[path = "traits.rs"]
pub mod traits;

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod legacy {

    use std::collections::{BTreeMap, HashMap};
    use std::hash::Hash;
    use std::marker::PhantomData;

    use dreamvm_term::{OffHeapTerm, ReprView, Term};

    pub use dreamvm_error::Class as ExceptionClass;

    /// An arbitrary-precision integer for values outside Rust's primitive integer
    /// ranges, re-exported so native crates do not need a separate `num-bigint`
    /// dependency.
    pub use num_bigint::BigInt;

    #[cfg(feature = "derive")]
    pub use dreamvm_nif_derive::{Decode, DecodeRef, Encode, Inspect};

    // Keep the resource surface together so a native author needs one import path.
    #[cfg(feature = "derive")]
    pub use dreamvm_nif_derive::resource;
    pub use dreamvm_resources::{
        NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
        ResourceState, resource_info_all, resource_info_one,
    };
    pub use dreamvm_term::ResourceRef;

    // Typed BEAM imports (calling Erlang/Elixir from Rust). The
    // `#[beam_module]` / `#[import]` macros generate over this surface.
    pub use crate::imports::ImportError;
    // `#[beam_module]` consumes its whole `mod` body, so the inner `#[import]` /
    // `#[import(inline)]` is an inert helper it parses -- not a separate macro.
    #[cfg(feature = "derive")]
    pub use dreamvm_nif_derive::beam_module;

    // Typed `application:get_env` accessors generated by `#[app_env]` / `#[env]`.
    pub use crate::app_env::{AppEnvError, AppEnvHost, AppEnvLookupError};
    // `#[app_env]` consumes its whole `mod` body, so the inner `#[env]` is an inert
    // helper it parses -- not a separate macro (mirrors `#[import]`).
    #[cfg(feature = "derive")]
    pub use dreamvm_nif_derive::app_env;

    /// Re-exported so `#[import]`-generated code needs only `dreamvm-nif` as a dep
    /// to submit its [`imports::BeamImportRegistration`] to the inventory set.
    #[doc(hidden)]
    pub use inventory;

    pub use crate::traits::{Decode, DecodeRef, Encode, Inspect};

    /// Decode one raw BIF argument through the typed term codec.
    ///
    /// Synchronous BIF bodies receive raw [`Term`] arguments from the dispatch
    /// layer. This helper keeps their conversions on the same [`Decode`] contract
    /// used by messages, imports, and application configuration.
    ///
    /// Most native authors should import this through
    /// `dreamvm_native::bif::decode_arg` or the SDK prelude.
    ///
    /// # Errors
    ///
    /// Returns [`ConvError`] when the term does not match `T`.
    #[inline]
    pub fn decode_arg<T: Decode>(term: &Term) -> Result<T, ConvError> {
        T::decode(TermRef::new(term))
    }

    /// Encode an owned Rust value as the raw term returned by a synchronous BIF.
    ///
    /// The owned handoff avoids an unnecessary clone when the codec supports it.
    /// Resource values remain shared reference-counted handles. Most native
    /// authors should import this through `dreamvm_native::bif::encode_return` or
    /// the SDK prelude.
    #[inline]
    pub fn encode_return<T: Encode>(value: T) -> Term {
        encode_owned_to_term(value)
    }

    // ---------------------------------------------------------------------------
    // TermRef -- the borrowed view
    // ---------------------------------------------------------------------------

    /// A borrowed, read-only view of a BEAM term.
    ///
    /// It is `Copy` but deliberately neither `Send` nor `Sync`. The lifetime is
    /// tied to the call slot, received message, or [`OwnedTerm`] that keeps its
    /// backing storage alive. Equality, ordering, and hashing use the same exact
    /// BEAM-term semantics as [`OwnedTerm`], without detaching the value.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct TermRef<'a> {
        term: &'a Term,
        /// `*const ()` makes the view `!Send`/`!Sync` while staying `Copy`.
        _not_send: PhantomData<*const ()>,
    }

    impl<'a> TermRef<'a> {
        /// Wrap a VM-internal term word for dispatch, derives, and test support.
        #[doc(hidden)]
        #[inline]
        pub fn new(term: &'a Term) -> Self {
            Self {
                term,
                _not_send: PhantomData,
            }
        }

        /// The underlying term word, for the VM-internal call sites the public
        /// API deliberately hides.
        #[doc(hidden)]
        #[inline]
        pub fn raw(self) -> &'a Term {
            self.term
        }

        /// Decode an owned value out of this view.
        ///
        /// # Errors
        ///
        /// Returns the [`ConvError`] `T::decode` produces when this term's shape
        /// does not match `T` -- a [`ConvErrorKind`] such as `WrongType`,
        /// `IntRange`, `Utf8`, `MissingKey`, `UnknownVariant`, or `NonAtomKey`,
        /// carrying the path to the failing nested field or element.
        #[inline]
        pub fn decode<T: Decode>(self) -> Result<T, ConvError> {
            T::decode(self)
        }

        /// Decode a borrowed value out of this view (zero-copy where the impl
        /// borrows).
        ///
        /// # Errors
        ///
        /// Returns the [`ConvError`] `T::decode_ref` produces when this term's
        /// shape does not match `T`, with the same [`ConvErrorKind`] causes as
        /// [`Self::decode`].
        #[inline]
        pub fn decode_ref<T: DecodeRef<'a>>(self) -> Result<T, ConvError> {
            T::decode_ref(self)
        }

        /// Compare with BEAM's coercing arithmetic order (`==` family).
        ///
        /// [`Ord`] uses BEAM's exact total term order, where integer `1` sorts
        /// before float `1.0`; this method treats those numerically equal values
        /// as equal.
        #[inline]
        pub fn cmp_arith(&self, other: &Self) -> std::cmp::Ordering {
            self.term.cmp_arith(other.term)
        }

        /// Detach this borrowed view into an owning, thread-safe term.
        ///
        /// The copy is explicit in the method name: the returned value no longer
        /// borrows the call slot or received message that backs this view.
        #[inline]
        pub fn to_owned(self) -> OwnedTerm {
            OwnedTerm(OffHeapTerm::detach(self.term))
        }
    }

    impl std::fmt::Debug for TermRef<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            // Delegate to the term's own Debug -- the view adds nothing.
            self.term.fmt(f)
        }
    }

    impl<'a> DecodeRef<'a> for TermRef<'a> {
        #[inline]
        fn decode_ref(term: TermRef<'a>) -> Result<Self, ConvError> {
            Ok(term)
        }
    }

    // ---------------------------------------------------------------------------
    // OwnedTerm -- the detached public owner
    // ---------------------------------------------------------------------------

    /// An owning, heap-independent BEAM term.
    ///
    /// `OwnedTerm` is the only public term shape that may cross threads or outlive
    /// a borrow. Use [`OwnedTerm::encode`] to build one from a Rust value,
    /// [`OwnedTerm::borrow`] to inspect or decode it, and [`TermRef::to_owned`] to
    /// detach an existing borrowed term. The VM's bare term word remains private.
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct OwnedTerm(OffHeapTerm);

    impl OwnedTerm {
        /// Encode `value` and detach the resulting term into owned storage.
        #[inline]
        pub fn encode<T: Encode + ?Sized>(value: &T) -> Self {
            Self(OffHeapTerm::detach(&encode_to_term(value)))
        }

        /// Encode an owned value, moving owned buffers where their codec supports
        /// the owned-handoff optimization.
        #[inline]
        pub fn encode_owned<T: Encode>(value: T) -> Self {
            Self(OffHeapTerm::detach(&encode_owned_to_term(value)))
        }

        /// Borrow this owned value as the canonical read-only term view.
        #[inline]
        pub fn borrow(&self) -> TermRef<'_> {
            TermRef::new(self.0.as_term())
        }

        /// Decode an owned Rust value from this term.
        ///
        /// # Errors
        ///
        /// Returns the [`ConvError`] the decode produces when this term's shape
        /// does not match `T`, with the same [`ConvErrorKind`] causes as
        /// [`TermRef::decode`].
        #[inline]
        pub fn decode<T: Decode>(&self) -> Result<T, ConvError> {
            self.borrow().decode()
        }

        /// Compare with BEAM's coercing arithmetic order (`==` family).
        ///
        /// `Ord` uses BEAM's exact total term order, where integer `1` sorts before
        /// float `1.0`; this method treats those numerically equal values as equal.
        #[inline]
        pub fn cmp_arith(&self, other: &Self) -> std::cmp::Ordering {
            self.0.cmp_arith(&other.0)
        }

        /// Wrap a VM-internal term at a cross-crate implementation seam.
        #[doc(hidden)]
        #[inline]
        pub fn from_raw(term: &Term) -> Self {
            Self(OffHeapTerm::detach(term))
        }

        /// Wrap detached VM storage without copying it.
        ///
        /// This is a cross-crate implementation seam. Application code should
        /// construct owned values with [`OwnedTerm::encode`] or
        /// [`OwnedTerm::encode_owned`].
        #[doc(hidden)]
        #[inline]
        pub fn from_off_heap(term: OffHeapTerm) -> Self {
            Self(term)
        }

        /// Return the detached VM storage without copying it.
        ///
        /// This is a cross-crate implementation seam for runtime channels whose
        /// internal storage predates the public [`OwnedTerm`] facade.
        #[doc(hidden)]
        #[inline]
        pub fn into_off_heap(self) -> OffHeapTerm {
            self.0
        }

        /// Return the VM-internal term at a cross-crate implementation seam.
        #[doc(hidden)]
        #[inline]
        pub fn into_raw(self) -> Term {
            self.0.into_term()
        }
    }

    impl Decode for OwnedTerm {
        #[inline]
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            Ok(term.to_owned())
        }
    }

    impl Encode for OwnedTerm {
        #[inline]
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(self.0.as_term().clone());
        }

        #[inline]
        fn encode_owned(self, builder: &mut TermBuilder) {
            builder.produce(self.into_raw());
        }
    }

    /// A BEAM exception detached from the process that raised it.
    ///
    /// The class and reason are preserved exactly. The stacktrace contains the
    /// runner's captured frames, or `[]` when the runtime has none. Both terms are
    /// owned so the exception can cross the scheduler boundary and outlive the
    /// runner process.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct BeamException {
        /// Whether the runner raised an `error`, `exit`, or `throw`.
        pub class: ExceptionClass,
        /// The unmodified exception reason.
        pub reason: OwnedTerm,
        /// The materialised BEAM stacktrace, or `[]` when the exception has none.
        pub stacktrace: OwnedTerm,
    }

    impl std::fmt::Display for BeamException {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}:{:?}", self.class.as_str(), self.reason)
        }
    }

    impl std::error::Error for BeamException {}

    // ---------------------------------------------------------------------------
    // TermBuilder -- the opaque construction sink
    // ---------------------------------------------------------------------------

    /// The opaque term-construction sink [`Encode`] writes into.
    ///
    /// An `Encode` implementation produces its term through this sink without
    /// naming the VM's underlying term word. Most
    /// structured types should derive [`Encode`]. A transparent wrapper can
    /// implement it by delegating to its inner value:
    ///
    /// ```
    /// use dreamvm_nif::{Encode, TermBuilder};
    ///
    /// struct UserId(u64);
    ///
    /// impl Encode for UserId {
    ///     fn encode(&self, builder: &mut TermBuilder) {
    ///         self.0.encode(builder);
    ///     }
    /// }
    /// ```
    ///
    /// Construction allocates through the ambient term arena. Native callbacks and
    /// scheduler threads install it; tests initialize safe thread-local storage on
    /// first use.
    pub struct TermBuilder {
        out: Option<Term>,
    }

    impl TermBuilder {
        /// A fresh, empty sink. Internal seam (the verbs and derives make one
        /// per encode).
        #[doc(hidden)]
        #[inline]
        pub fn new() -> Self {
            Self { out: None }
        }

        /// Produce the encoded term. An `Encode` impl calls this exactly once;
        /// the derives and scalar impls uphold that contract.
        #[doc(hidden)]
        #[inline]
        pub fn produce(&mut self, term: Term) {
            assert!(self.out.is_none(), "Encode must produce exactly one term");
            self.out = Some(term);
        }

        /// Take the produced term. Internal seam.
        #[doc(hidden)]
        #[inline]
        pub fn finish(self) -> Term {
            self.out
                .expect("Encode must produce exactly one term before finish()")
        }
    }

    impl Default for TermBuilder {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Encode a value to a term word at the VM-internal seam. What the dispatch
    /// layer / verbs call; not a stable public API.
    #[doc(hidden)]
    #[inline]
    pub fn encode_to_term<T: Encode + ?Sized>(v: &T) -> Term {
        let mut b = TermBuilder::new();
        v.encode(&mut b);
        b.finish()
    }

    /// Encode a value to a term word BY VALUE, driving the owned-handoff seam
    /// ([`Encode::encode_owned`]). What the verbs call when they OWN the argument
    /// (`send`/`reply`/`call` consume their payload), so an owned buffer moves
    /// rather than clones. Not a stable public API.
    #[doc(hidden)]
    #[inline]
    pub fn encode_owned_to_term<T: Encode>(v: T) -> Term {
        let mut b = TermBuilder::new();
        v.encode_owned(&mut b);
        b.finish()
    }

    /// VM-internal ergonomic extension: encode `self` to a bare term word.
    /// Blanket over every [`Encode`] type -- the method-call sibling of
    /// [`encode_to_term`] for the internal call sites (bif crates, dispatch).
    /// Not a stable public API; the public surface never names `Term`.
    #[doc(hidden)]
    pub trait EncodeExt: Encode {
        #[inline]
        fn to_term(&self) -> Term {
            encode_to_term(self)
        }

        /// By-value sibling of [`to_term`](Self::to_term): consumes `self` through
        /// the owned-handoff seam so an owned buffer moves instead of cloning.
        #[inline]
        fn into_term(self) -> Term
        where
            Self: Sized,
        {
            encode_owned_to_term(self)
        }
    }
    #[doc(hidden)]
    impl<T: Encode + ?Sized> EncodeExt for T {}

    // ---------------------------------------------------------------------------
    // The traits
    // ---------------------------------------------------------------------------

    /// Why a decode failed, including the path to the offending value when known.
    ///
    /// Derived decoders and the standard container implementations add field and
    /// element context as they descend. Use [`path`](Self::path) for the complete
    /// path and [`kind`](Self::kind) for a testable description of the failure.
    /// At a raw boundary, conversion errors become `error:badarg` via
    /// [`From<ConvError>`] for [`dreamvm_error::Exception`]. Application BIF shims
    /// generated through `dreamvm-native` preserve the same reason and also attach
    /// the argument position and this error's display text as EEP-54 diagnostic
    /// metadata.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ConvError {
        path: Option<Box<ConvErrorPath>>,
        kind: ConvErrorKind,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ConvErrorPath {
        display: String,
        segments: Vec<ConvErrorPathSegment>,
    }

    /// One typed step on the path to a failed nested conversion.
    ///
    /// [`ConvError::path`] provides the complete path as display text.
    /// [`ConvError::path_segments`] keeps the same information matchable for code
    /// that needs to distinguish a struct field from a collection index or map
    /// entry.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ConvErrorPathSegment {
        /// A derived struct field or enum payload field, named by its BEAM wire
        /// name after applying `#[term(rename = "...")]`.
        Field(&'static str),
        /// A zero-based list or tuple position.
        Index(usize),
        /// The key side of a collection map entry.
        MapKey,
        /// The value side of a collection map entry.
        MapValue,
    }

    /// The concrete reason a [`ConvError`] occurred.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ConvErrorKind {
        /// A term had a different shape from the requested Rust type.
        WrongType {
            /// The expected BEAM term shape.
            expected: String,
            /// A bounded description of the received term shape.
            got: String,
        },
        /// An integer did not fit the requested Rust integer type.
        IntRange {
            /// The target Rust integer type (`"u32"`, for example).
            target: &'static str,
        },
        /// A binary was not valid UTF-8.
        Utf8 {
            /// The byte offset before which the input was valid UTF-8.
            valid_up_to: usize,
        },
        /// A required field was absent from a derived map.
        MissingKey {
            /// The BEAM atom key used by the wire format.
            key: &'static str,
        },
        /// A derived enum could not match the received term to a variant.
        UnknownVariant {
            /// The variant tags or names accepted by the derived decoder.
            expected: Vec<&'static str>,
            /// A bounded description of the received term shape or tag.
            got: String,
        },
        /// A derived struct or named enum payload contained a non-atom key.
        NonAtomKey {
            /// The shape of the offending key.
            got: String,
        },
        /// A list ended in a non-list tail.
        ImproperList {
            /// The shape of the improper tail.
            got_tail: String,
        },
    }

    impl ConvError {
        /// Build a type-mismatch error from the expected description and received
        /// term. This is useful in hand-written [`Decode`] implementations.
        pub fn wrong_type(expected: impl Into<String>, got: TermRef<'_>) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::WrongType {
                    expected: expected.into(),
                    got: describe_term(got.raw()),
                },
            }
        }

        /// Build an integer range error for `target`.
        pub fn int_range(target: &'static str) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::IntRange { target },
            }
        }

        /// Build an invalid UTF-8 error.
        pub fn invalid_utf8(valid_up_to: usize) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::Utf8 { valid_up_to },
            }
        }

        /// Build a missing-map-field error.
        pub fn missing_key(key: &'static str) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::MissingKey { key },
            }
        }

        /// Build an enum mismatch with the accepted variant tags or names.
        pub fn unknown_variant(expected: &[&'static str], got: TermRef<'_>) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::UnknownVariant {
                    expected: expected.to_vec(),
                    got: describe_term(got.raw()),
                },
            }
        }

        /// Build an error for a non-atom key in a derived map shape.
        pub fn non_atom_key(got: TermRef<'_>) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::NonAtomKey {
                    got: describe_term(got.raw()),
                },
            }
        }

        /// Build an error for an improper list tail.
        pub fn improper_list(got_tail: TermRef<'_>) -> Self {
            Self {
                path: None,
                kind: ConvErrorKind::ImproperList {
                    got_tail: describe_term(got_tail.raw()),
                },
            }
        }

        /// The field and container path to the failing value, when available.
        ///
        /// Map field names use their BEAM wire names after `#[term(rename = ...)]`.
        /// Container indexes are zero-based.
        pub fn path(&self) -> Option<&str> {
            self.path.as_deref().map(|path| path.display.as_str())
        }

        /// The typed field, index, and map-entry steps to the failing value.
        ///
        /// Segments run from the outermost value toward the failure. A root-level
        /// failure has an empty slice.
        pub fn path_segments(&self) -> &[ConvErrorPathSegment] {
            self.path
                .as_deref()
                .map_or(&[], |path| path.segments.as_slice())
        }

        /// The concrete conversion failure without its surrounding path.
        pub fn kind(&self) -> &ConvErrorKind {
            &self.kind
        }

        /// Add an outer map field or enum variant to this error's path.
        #[doc(hidden)]
        pub fn at_field(self, field: &'static str) -> Self {
            self.at_segment(ConvErrorPathSegment::Field(field))
        }

        /// Add an outer tuple or list index to this error's path.
        #[doc(hidden)]
        pub fn at_index(self, index: usize) -> Self {
            self.at_segment(ConvErrorPathSegment::Index(index))
        }

        /// Mark the failing value as a collection map key.
        #[doc(hidden)]
        pub fn at_map_key(self) -> Self {
            self.at_segment(ConvErrorPathSegment::MapKey)
        }

        /// Mark the failing value as a collection map value.
        #[doc(hidden)]
        pub fn at_map_value(self) -> Self {
            self.at_segment(ConvErrorPathSegment::MapValue)
        }

        fn at_segment(mut self, segment: ConvErrorPathSegment) -> Self {
            let display = match segment {
                ConvErrorPathSegment::Field(field) => field.to_owned(),
                ConvErrorPathSegment::Index(index) => format!("[{index}]"),
                ConvErrorPathSegment::MapKey => "[key]".to_owned(),
                ConvErrorPathSegment::MapValue => "[value]".to_owned(),
            };
            self.path = Some(match self.path.take() {
                None => Box::new(ConvErrorPath {
                    display,
                    segments: vec![segment],
                }),
                Some(mut path) => {
                    path.display = if path.display.starts_with('[') {
                        format!("{display}{}", path.display)
                    } else {
                        format!("{display}.{}", path.display)
                    };
                    path.segments.insert(0, segment);
                    path
                }
            });
            self
        }
    }

    impl std::fmt::Display for ConvError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            if let Some(path) = &self.path {
                write!(f, "at {}: ", path.display)?;
            }
            match &self.kind {
                ConvErrorKind::WrongType { expected, got } => {
                    write!(f, "expected {expected}, got {got}")
                }
                ConvErrorKind::IntRange { target } => {
                    write!(
                        f,
                        "expected integer fitting {target}, got integer outside that range"
                    )
                }
                ConvErrorKind::Utf8 { valid_up_to } => {
                    write!(
                        f,
                        "expected UTF-8 binary, got invalid UTF-8 at byte {valid_up_to}"
                    )
                }
                ConvErrorKind::MissingKey { key: _ } if self.path.is_some() => {
                    f.write_str("required map field is missing")
                }
                ConvErrorKind::MissingKey { key } => {
                    write!(f, "required map key {key:?} is missing")
                }
                ConvErrorKind::UnknownVariant { expected, got } => {
                    write!(
                        f,
                        "expected enum variant {}, got {got}",
                        expected.join(" | ")
                    )
                }
                ConvErrorKind::NonAtomKey { got } => {
                    write!(f, "expected atom map key, got {got}")
                }
                ConvErrorKind::ImproperList { got_tail } => {
                    write!(f, "expected proper list, got improper tail {got_tail}")
                }
            }
        }
    }

    impl std::error::Error for ConvError {}

    impl From<ConvError> for dreamvm_error::Exception {
        /// Every decode failure surfaces to Erlang as `error:badarg`, the same
        /// contract a C NIF's `enif_get_*` failure produces. It is built via
        /// `badarg_no_interner` so the conversion path needs no atom interner.
        fn from(_e: ConvError) -> Self {
            dreamvm_error::Exception::badarg_no_interner()
        }
    }

    /// Turn a typed DREAM-native argument failure into an EEP-54 `badarg`.
    ///
    /// Application `#[bif]` shims generated through `dreamvm-native` call this
    /// after decoding fails. The exception keeps the ordinary BEAM `error:badarg`
    /// reason while its top stack frame records the public native MFA, the actual
    /// arguments, the declared Rust parameter type, and a user-facing explanation
    /// for the one-based argument position. `erl_error` renders that explanation
    /// through DREAM's linked `dreamvm_native_errors:format_error/2` callback.
    ///
    /// This is a generated-code seam rather than an author-facing conversion API.
    /// Rustler-authored shims deliberately keep Rustler's stock bare-`badarg`
    /// behavior and do not call it.
    #[doc(hidden)]
    pub fn native_argument_decode_exception(
        error: ConvError,
        module: &'static str,
        function: &'static str,
        argument_position: usize,
        rust_type: &'static str,
        args: &[Term],
    ) -> dreamvm_error::Exception {
        debug_assert!(argument_position > 0);

        let atom = |name: &str| {
            Term::atom(
                erly_symbols::Atom::from_utf8(name.as_bytes())
                    .expect("generated native diagnostic names are valid atoms"),
            )
        };
        let mut argument_list = Term::nil();
        for argument in args.iter().rev() {
            argument_list = Term::cons(argument.clone(), argument_list);
        }
        let cause = Term::map_from_pairs(vec![(
            Term::int(argument_position as i64),
            Term::binary(format!("Rust type {rust_type}: {error}").into_bytes()),
        )]);
        let error_info = Term::map_from_pairs(vec![
            (atom("cause"), cause),
            (atom("module"), atom("dreamvm_native_errors")),
        ]);

        dreamvm_error::Exception::badarg_no_interner()
            .with_synthetic_top_frame(atom(module), atom(function), argument_list)
            .with_top_frame_error_info(error_info)
    }

    fn describe_term(term: &Term) -> String {
        match term.view() {
            ReprView::Int(_) | ReprView::BigInt(_) => "integer".to_owned(),
            ReprView::Float(_) => "float".to_owned(),
            ReprView::Atom(atom) => format!("atom {:?}", atom.atom().as_str()),
            ReprView::Ref(_) => "reference".to_owned(),
            ReprView::Fun(_) => "function".to_owned(),
            ReprView::Port(_) => "port".to_owned(),
            ReprView::Resource(resource) => format!("resource {:?}", resource.type_name()),
            ReprView::Pid(_) => "pid".to_owned(),
            ReprView::Tuple(elements) => {
                if let Some(tag) = elements.first().and_then(Term::as_atom) {
                    format!(
                        "tuple tagged atom {:?} with {} elements",
                        tag.atom().as_str(),
                        elements.len()
                    )
                } else {
                    format!("tuple with {} elements", elements.len())
                }
            }
            ReprView::Map(map) => format!("map with {} entries", map.as_slice().len()),
            ReprView::HamtMap(map) => format!("map with {} entries", map.len()),
            ReprView::Nil => "empty list".to_owned(),
            ReprView::Cons(_, _) => "list".to_owned(),
            ReprView::Binary(bytes) => format!("binary ({} bytes)", bytes.len()),
            ReprView::BitBinary(bits) => format!("bitstring ({} bits)", bits.bit_len()),
            ReprView::NonValue => "internal non-value".to_owned(),
            ReprView::MatchContext(_) => "internal match context".to_owned(),
            ReprView::NativeRecord(_) => "native record".to_owned(),
        }
    }

    // --- BEAM identities -------------------------------------------------------
    //
    // DREAM's wrapper identities retain the VM provenance carried by an in-memory
    // term. These are the right codecs for runtime-facing Rust APIs that may send
    // the decoded value back into the same VM.

    impl Decode for dreamvm_term::Pid {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_pid()
                .cloned()
                .ok_or_else(|| ConvError::wrong_type("pid", term))
        }
    }

    impl Encode for dreamvm_term::Pid {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::pid(self.clone()));
        }
    }

    impl Decode for dreamvm_term::Ref {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_reference()
                .cloned()
                .ok_or_else(|| ConvError::wrong_type("reference", term))
        }
    }

    impl Encode for dreamvm_term::Ref {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::reference(self.clone()));
        }
    }

    impl Decode for dreamvm_term::Port {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_port()
                .cloned()
                .ok_or_else(|| ConvError::wrong_type("port", term))
        }
    }

    impl Encode for dreamvm_term::Port {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::port(self.clone()));
        }
    }

    // Canonical erly identity values deliberately carry no DREAM VM provenance.
    // Decoding projects the wire-visible value, while encoding imports it as an
    // external identity. Use the dreamvm-term wrappers above when local routing
    // authority must survive an in-memory native round trip.

    impl Decode for erly_symbols::Pid {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_pid()
                .map(dreamvm_term::Pid::to_erly)
                .ok_or_else(|| ConvError::wrong_type("pid", term))
        }
    }

    impl Encode for erly_symbols::Pid {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::pid(dreamvm_term::Pid::external(self.clone())));
        }
    }

    impl Decode for erly_symbols::Ref {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_reference()
                .map(dreamvm_term::Ref::to_erly)
                .ok_or_else(|| ConvError::wrong_type("reference", term))
        }
    }

    impl Encode for erly_symbols::Ref {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::reference(dreamvm_term::Ref::external(self.clone())));
        }
    }

    impl Decode for erly_symbols::Port {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            term.raw()
                .as_port()
                .map(dreamvm_term::Port::to_erly)
                .ok_or_else(|| ConvError::wrong_type("port", term))
        }
    }

    impl Encode for erly_symbols::Port {
        fn encode(&self, builder: &mut TermBuilder) {
            builder.produce(Term::port(dreamvm_term::Port::external(self.clone())));
        }
    }

    // --- integer scalars -------------------------------------------------------
    //
    // Decode routes through both integer reprs: `as_int` covers the i61 smallint
    // fast path; `BigInt` covers i64-range values above the i61 boundary AND true
    // bignums (`Term::int(i64::MAX)` boxes as a bignum, so a smallint-only decode
    // would wrongly reject legitimate large integers). Out-of-range for the target
    // width is `IntRange`, matching a C NIF's `enif_get_*` returning false.

    #[inline]
    fn narrow_int<T: TryFrom<i64>>(i: i64, target: &'static str) -> Result<T, ConvError> {
        T::try_from(i).map_err(|_| ConvError::int_range(target))
    }

    macro_rules! impl_int {
        ($t:ty, $expected:literal, $to_big:ident, |$s:ident| $enc:expr) => {
            impl Decode for $t {
                #[inline]
                fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
                    match t.raw().view() {
                        ReprView::Int(i) => narrow_int::<$t>(i, $expected),
                        ReprView::BigInt(b) => num_traits::ToPrimitive::$to_big(b)
                            .ok_or_else(|| ConvError::int_range($expected)),
                        _ => Err(ConvError::wrong_type("integer", t)),
                    }
                }
            }

            // A Copy scalar owns its data and carries no borrow, so it satisfies
            // `DecodeRef<'a>` for ANY `'a` -- decoding an owned copy. This is what
            // lets a zero-copy `#[derive(DecodeRef)]` struct hold a scalar field
            // alongside its `&str`/`&[u8]` borrows. `String`/`Vec<u8>` deliberately
            // stay `Decode`-only: they allocate, so borrowing is `&str`/`&[u8]`.
            impl<'a> DecodeRef<'a> for $t {
                #[inline]
                fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
                    <Self as Decode>::decode(t)
                }
            }

            impl Encode for $t {
                #[inline]
                fn encode(&self, b: &mut TermBuilder) {
                    let $s = *self;
                    b.produce($enc)
                }
            }
        };
    }

    // Widths that always fit i64 encode via `Term::int`; the two that can exceed it
    // (u64, usize) encode via `Term::bigint`, which demotes back to a smallint when
    // the value fits (so small values still land as immediates).
    impl_int!(i8, "i8", to_i8, |s| Term::int(i64::from(s)));
    impl_int!(i16, "i16", to_i16, |s| Term::int(i64::from(s)));
    impl_int!(i32, "i32", to_i32, |s| Term::int(i64::from(s)));
    impl_int!(i64, "i64", to_i64, |s| Term::int(s));
    impl_int!(isize, "isize", to_isize, |s| Term::int(s as i64));
    impl_int!(u8, "u8", to_u8, |s| Term::int(i64::from(s)));
    impl_int!(u16, "u16", to_u16, |s| Term::int(i64::from(s)));
    impl_int!(u32, "u32", to_u32, |s| Term::int(i64::from(s)));
    impl_int!(u64, "u64", to_u64, |s| Term::bigint(
        num_bigint::BigInt::from(s)
    ));
    impl_int!(usize, "usize", to_usize, |s| Term::bigint(
        num_bigint::BigInt::from(s)
    ));
    // The term representation already supports arbitrary precision, so 128-bit
    // targets route through the same `narrow_int` (from the smallint
    // band) / `ToPrimitive` (from a true bignum) path as the word-width scalars.
    // Encode via `Term::bigint`, which demotes back to an immediate when the value
    // fits i61 -- so `1i128` still lands as a smallint, `i128::MAX` as a bignum.
    impl_int!(i128, "i128", to_i128, |s| Term::bigint(
        num_bigint::BigInt::from(s)
    ));
    impl_int!(u128, "u128", to_u128, |s| Term::bigint(
        num_bigint::BigInt::from(s)
    ));

    // --- other scalars ---------------------------------------------------------

    impl Decode for bool {
        /// Decodes the atoms `true` and `false` by string content. No atom-table
        /// lookup or interner is touched; any other atom is `WrongType`.
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let atom = t
                .raw()
                .as_atom()
                .ok_or_else(|| ConvError::wrong_type("boolean atom true or false", t))?;
            match atom.atom().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(ConvError::wrong_type("boolean atom true or false", t)),
            }
        }
    }

    impl<'a> DecodeRef<'a> for bool {
        #[inline]
        fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
            <Self as Decode>::decode(t)
        }
    }

    impl Encode for bool {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            // First-party name -> untabled atom; bounded by the type, not by input.
            b.produce(Term::atom(erly_symbols::Atom::known(if *self {
                "true"
            } else {
                "false"
            })))
        }
    }

    impl Decode for f64 {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            t.raw()
                .as_float()
                .ok_or_else(|| ConvError::wrong_type("float", t))
        }
    }

    impl<'a> DecodeRef<'a> for f64 {
        #[inline]
        fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
            <Self as Decode>::decode(t)
        }
    }

    impl Encode for f64 {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::float(*self))
        }
    }

    impl Decode for f32 {
        /// Decodes a BEAM float (always f64) and narrows. Documented lossy: values
        /// outside f32's range become +/-inf, matching a plain `as f32` cast.
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            t.raw()
                .as_float()
                .map(|v| v as f32)
                .ok_or_else(|| ConvError::wrong_type("float", t))
        }
    }

    impl<'a> DecodeRef<'a> for f32 {
        #[inline]
        fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
            <Self as Decode>::decode(t)
        }
    }

    impl Encode for f32 {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::float(f64::from(*self)))
        }
    }

    /// An atom decodes to / encodes from the canonical `erly_symbols::Atom`
    /// (`Arc<str>`). Decode clones the existing content-addressed atom; it does
    /// not intern, so it cannot grow the atom table.
    impl Decode for erly_symbols::Atom {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            t.raw()
                .as_atom()
                .map(|a| a.atom().clone())
                .ok_or_else(|| ConvError::wrong_type("atom", t))
        }
    }

    impl Encode for erly_symbols::Atom {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::atom(self.clone()))
        }
    }

    // --- the zero-copy borrowed decode set --------------------------------------

    impl<'term, 'borrow> DecodeRef<'term> for &'borrow [u8]
    where
        'term: 'borrow,
    {
        /// **Zero-copy**: aliases the term's byte backing. A sub-byte (non
        /// byte-aligned) bitstring or a non-binary term is `WrongType`.
        #[inline]
        fn decode_ref(t: TermRef<'term>) -> Result<Self, ConvError> {
            t.raw()
                .as_binary()
                .ok_or_else(|| ConvError::wrong_type("binary", t))
        }
    }

    impl<'term, 'borrow> DecodeRef<'term> for &'borrow str
    where
        'term: 'borrow,
    {
        /// **Zero-copy**: aliases the term's byte backing, then validates UTF-8
        /// (invalid -> `Utf8`).
        #[inline]
        fn decode_ref(t: TermRef<'term>) -> Result<Self, ConvError> {
            let bytes = t
                .raw()
                .as_binary()
                .ok_or_else(|| ConvError::wrong_type("binary", t))?;
            std::str::from_utf8(bytes).map_err(|error| ConvError::invalid_utf8(error.valid_up_to()))
        }
    }

    // --- owned binary + string (allocate; not part of the zero-alloc set) ------
    //
    // A binary decodes OWNED as [`Bytes`], not `Vec<u8>`: `Vec<T>` is the proper-
    // list container (see below), so the byte-buffer type must be distinct
    // (the serde `ByteBuf` split). `String` decodes a UTF-8 binary -- Elixir text
    // is a binary.

    /// An owned byte buffer that decodes from / encodes to a BEAM **binary**
    /// (`<<...>>`).
    ///
    /// Reach for `Bytes` (or `&[u8]`) for binary data. It is the owned
    /// counterpart of the borrowed [`&[u8]`](DecodeRef), and distinct from
    /// `Vec<u8>`, which is the proper-list container (`[b0, b1, ...]`). By-value
    /// encoding avoids cloning the buffer before DREAM constructs the term binary.
    /// Use [`Bytes::as_slice`], [`AsRef<[u8]>`](AsRef), or dereferencing to inspect
    /// the contents. [`Borrow<[u8]>`](std::borrow::Borrow) also permits borrowed
    /// slice lookup in maps and sets keyed by `Bytes`. Use [`Bytes::into_vec`] when
    /// ownership of a `Vec<u8>` is needed.
    ///
    /// Derived protocols require an explicit marker for the less-common byte-list
    /// shape:
    ///
    /// ```
    /// use dreamvm_nif::{Bytes, Decode, Encode};
    ///
    /// #[derive(Encode, Decode)]
    /// struct Payload {
    ///     binary: Bytes,
    ///     #[term(byte_list)]
    ///     integer_list: Vec<u8>,
    /// }
    /// ```
    ///
    /// `#[term(byte_list)]` confirms the existing list semantics; it does not
    /// provide a second way to encode a binary.
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct Bytes(Vec<u8>);

    impl Bytes {
        /// Copy a byte slice into an owned BEAM binary value.
        #[inline]
        pub fn copy_from_slice(bytes: &[u8]) -> Self {
            Self(bytes.to_vec())
        }

        /// View the bytes as a slice.
        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            &self.0
        }
        /// Consume into the underlying `Vec<u8>`.
        #[inline]
        pub fn into_vec(self) -> Vec<u8> {
            self.0
        }
    }

    impl From<Vec<u8>> for Bytes {
        #[inline]
        fn from(v: Vec<u8>) -> Self {
            Bytes(v)
        }
    }
    impl From<Bytes> for Vec<u8> {
        #[inline]
        fn from(b: Bytes) -> Self {
            b.0
        }
    }
    impl std::ops::Deref for Bytes {
        type Target = [u8];
        #[inline]
        fn deref(&self) -> &[u8] {
            &self.0
        }
    }
    impl AsRef<[u8]> for Bytes {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl std::borrow::Borrow<[u8]> for Bytes {
        #[inline]
        fn borrow(&self) -> &[u8] {
            &self.0
        }
    }

    impl Decode for Bytes {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            t.raw()
                .as_binary()
                .map(|b| Bytes(b.to_vec()))
                .ok_or_else(|| ConvError::wrong_type("binary", t))
        }
    }

    impl Encode for Bytes {
        /// Encoding by reference clones the buffer before constructing the term.
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::binary(self.0.clone()))
        }

        /// Encoding by value avoids the preliminary buffer clone.
        #[inline]
        fn encode_owned(self, b: &mut TermBuilder) {
            b.produce(Term::binary(self.0))
        }
    }

    /// An owned byte buffer that decodes from / encodes to a BEAM proper list of
    /// integers (`[b0, b1, ...]`).
    ///
    /// `ByteList` makes the uncommon byte-list protocol explicit in typed BIF,
    /// import, and application-environment signatures. Use [`Bytes`] when the
    /// wire value is a binary. Ordinary `Vec<T>` remains the generic proper-list
    /// codec; derived fields may instead acknowledge an intentional `Vec<u8>` with
    /// `#[term(byte_list)]`. Maps and sets keyed by `ByteList` accept borrowed
    /// byte slices for lookup through [`Borrow<[u8]>`](std::borrow::Borrow).
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct ByteList(Vec<u8>);

    impl ByteList {
        /// Copy a byte slice into an owned BEAM byte-list value.
        #[inline]
        pub fn copy_from_slice(bytes: &[u8]) -> Self {
            Self(bytes.to_vec())
        }

        /// View the bytes as a slice.
        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            &self.0
        }

        /// Consume into the underlying `Vec<u8>`.
        #[inline]
        pub fn into_vec(self) -> Vec<u8> {
            self.0
        }
    }

    impl From<Vec<u8>> for ByteList {
        #[inline]
        fn from(value: Vec<u8>) -> Self {
            Self(value)
        }
    }

    impl From<ByteList> for Vec<u8> {
        #[inline]
        fn from(value: ByteList) -> Self {
            value.0
        }
    }

    impl std::ops::Deref for ByteList {
        type Target = [u8];

        #[inline]
        fn deref(&self) -> &[u8] {
            &self.0
        }
    }

    impl AsRef<[u8]> for ByteList {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl std::borrow::Borrow<[u8]> for ByteList {
        #[inline]
        fn borrow(&self) -> &[u8] {
            &self.0
        }
    }

    impl Decode for ByteList {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            Vec::<u8>::decode(t).map(Self)
        }
    }

    impl Encode for ByteList {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            self.0.encode(b)
        }

        #[inline]
        fn encode_owned(self, b: &mut TermBuilder) {
            self.0.encode_owned(b)
        }
    }

    impl Decode for String {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            <&str>::decode_ref(t).map(str::to_owned)
        }
    }

    impl Encode for str {
        /// Encoding borrowed text copies its bytes directly into the term.
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::binary(self.as_bytes().to_vec()))
        }
    }

    impl Encode for String {
        /// Encoding by reference copies the string bytes.
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::binary(self.as_bytes().to_vec()))
        }

        /// Encoding by value avoids the preliminary string copy.
        #[inline]
        fn encode_owned(self, b: &mut TermBuilder) {
            b.produce(Term::binary(self.into_bytes()))
        }
    }

    // --- arbitrary-precision integers ------------------------------------------
    //
    // `i128`/`u128` route through the fixed-width `impl_int!` macro above; the
    // unbounded `BigInt` target is hand-written. All three read either integer
    // repr (immediate smallint or boxed bignum). `BigInt` is `Decode`-only (it
    // allocates -- like `String`, borrowing does not apply), so a `DecodeRef`
    // struct cannot carry a `BigInt` field, which the trait bound reports.

    impl Decode for BigInt {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            match t.raw().view() {
                ReprView::Int(i) => Ok(BigInt::from(i)),
                ReprView::BigInt(b) => Ok(b.clone()),
                _ => Err(ConvError::wrong_type("integer", t)),
            }
        }
    }

    impl Encode for BigInt {
        /// Encodes through `Term::bigint`, which demotes to an immediate smallint
        /// when the value fits i61 (so `BigInt::from(5)` and `Term::int(5)` produce
        /// the same canonical term).
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::bigint(self.clone()))
        }
    }

    // --- containers -------------------------------------------------------------
    //
    // DecodeRef is deliberately not implemented for Vec<T>, maps, or bignums:
    // they allocate owned output. Tuples and Option borrow when their elements do.

    /// `Vec<T>` <-> a proper Erlang list (`[e0, e1, ...]`). Decode walks the cons
    /// spine iteratively, so deeply nested input cannot overflow the Rust stack;
    /// encode builds the spine. A byte vector is a list of small integers, not a
    /// binary; decode a binary as [`Bytes`] or `&[u8]`.
    impl<T: Decode> Decode for Vec<T> {
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let head = t.raw();
            let mut cursor: &Term = head;
            let mut out = Vec::new();
            loop {
                match cursor.view() {
                    ReprView::Nil => return Ok(out),
                    ReprView::Cons(h, tail) => {
                        let index = out.len();
                        out.push(
                            T::decode(TermRef::new(h)).map_err(|error| error.at_index(index))?,
                        );
                        cursor = tail;
                    }
                    // A non-nil, non-cons term. If we never advanced past the head
                    // it was not a list at all; otherwise the proper-list spine
                    // ended in an improper tail, which must not be truncated.
                    _ => {
                        return Err(if std::ptr::eq(cursor, head) {
                            ConvError::wrong_type("list", t)
                        } else {
                            ConvError::improper_list(TermRef::new(cursor)).at_index(out.len())
                        });
                    }
                }
            }
        }
    }

    /// Encode `Vec<T>` as a proper list.
    ///
    /// A `Vec<u8>` follows the same rule and becomes a list of integers such as
    /// `[104, 105]`, not a BEAM binary. A derived field containing `Vec<u8>` must
    /// use `#[term(byte_list)]` to acknowledge that shape. Use [`Bytes`] for an
    /// owned binary or `&[u8]` for a borrowed one.
    impl<T: Encode> Encode for Vec<T> {
        fn encode(&self, b: &mut TermBuilder) {
            // Build tail-first so the resulting cons spine is in element order.
            let mut list = Term::nil();
            for elem in self.iter().rev() {
                list = Term::cons(encode_to_term(elem), list);
            }
            b.produce(list)
        }

        fn encode_owned(self, b: &mut TermBuilder) {
            let mut list = Term::nil();
            for elem in self.into_iter().rev() {
                list = Term::cons(encode_owned_to_term(elem), list);
            }
            b.produce(list)
        }
    }

    /// Encode a borrowed slice as a proper Erlang list without first collecting
    /// its elements into an owned vector.
    impl<T: Encode> Encode for [T] {
        fn encode(&self, b: &mut TermBuilder) {
            let mut list = Term::nil();
            for elem in self.iter().rev() {
                list = Term::cons(encode_to_term(elem), list);
            }
            b.produce(list)
        }
    }

    /// Rust's unit value `()` <-> the empty BEAM tuple `{}`.
    ///
    /// This matches Rustler's unit codec. It is distinct from the atom `nil`,
    /// which is the wire representation for [`Option::None`].
    impl Decode for () {
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            match t.raw().as_tuple() {
                Some([]) => Ok(()),
                _ => Err(ConvError::wrong_type("tuple with 0 elements", t)),
            }
        }
    }

    impl DecodeRef<'_> for () {
        fn decode_ref(t: TermRef<'_>) -> Result<Self, ConvError> {
            <Self as Decode>::decode(t)
        }
    }

    impl Encode for () {
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::tuple(Vec::new()));
        }
    }

    /// Tuples `(A,)`..`(A, .., H)` <-> Erlang tuples `{A}`..`{A, .., H}` of the
    /// same arity. Decode requires the exact arity (a tuple slot cannot be
    /// omitted, unlike a map field). A tuple borrows where its elements do, so it
    /// carries `DecodeRef` alongside `Decode`.
    macro_rules! impl_tuple {
    ($arity:literal; $($t:ident $idx:tt),+) => {
        impl<$($t: Decode),+> Decode for ($($t,)+) {
            fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
                let expected = format!("tuple with {} elements", $arity);
                let elems = t
                    .raw()
                    .as_tuple()
                    .ok_or_else(|| ConvError::wrong_type(expected.clone(), t))?;
                if elems.len() != $arity {
                    return Err(ConvError::wrong_type(expected, t));
                }
                Ok(( $( $t::decode(TermRef::new(&elems[$idx]))
                    .map_err(|error| error.at_index($idx))?, )+ ))
            }
        }
        impl<'a, $($t: DecodeRef<'a>),+> DecodeRef<'a> for ($($t,)+) {
            fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
                let expected = format!("tuple with {} elements", $arity);
                let elems = t
                    .raw()
                    .as_tuple()
                    .ok_or_else(|| ConvError::wrong_type(expected.clone(), t))?;
                if elems.len() != $arity {
                    return Err(ConvError::wrong_type(expected, t));
                }
                Ok(( $( $t::decode_ref(TermRef::new(&elems[$idx]))
                    .map_err(|error| error.at_index($idx))?, )+ ))
            }
        }
        impl<$($t: Encode),+> Encode for ($($t,)+) {
            fn encode(&self, b: &mut TermBuilder) {
                b.produce(Term::tuple(::std::vec![ $( encode_to_term(&self.$idx) ),+ ]))
            }

            fn encode_owned(self, b: &mut TermBuilder) {
                b.produce(Term::tuple(::std::vec![ $( encode_owned_to_term(self.$idx) ),+ ]))
            }
        }
    };
}
    impl_tuple!(1; A 0);
    impl_tuple!(2; A 0, B 1);
    impl_tuple!(3; A 0, B 1, C 2);
    impl_tuple!(4; A 0, B 1, C 2, D 3);
    impl_tuple!(5; A 0, B 1, C 2, D 3, E 4);
    impl_tuple!(6; A 0, B 1, C 2, D 3, E 4, F 5);
    impl_tuple!(7; A 0, B 1, C 2, D 3, E 4, F 5, G 6);
    impl_tuple!(8; A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

    /// Content-compare a term's atom name (borrowing, no atom-table interaction).
    #[inline]
    fn is_nil_atom(t: &Term) -> bool {
        t.as_atom()
            .map(|a| a.atom().as_str() == "nil")
            .unwrap_or(false)
    }

    /// `Option<T>` as a bare container: `None` is the atom `nil`, `Some(v)` is
    /// `v`'s own encoding. The `nil` convention matches Elixir, whose `nil` is the
    /// atom `nil`, so an Elixir `nil` round-trips through `None`.
    ///
    /// This is distinct from a derived struct field of type `Option<T>`, which is
    /// the absent-key mechanism the derive handles (an absent map key decodes to
    /// `None`, and `None` omits the key on encode). That path is not routed through
    /// this container impl. A `Some` holding a value that is itself the atom `nil`
    /// is the one ambiguous case, so avoid `Option<Atom>` over an atom that may be
    /// `nil`.
    impl<T: Decode> Decode for Option<T> {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            if is_nil_atom(t.raw()) {
                Ok(None)
            } else {
                Ok(Some(T::decode(t)?))
            }
        }
    }

    impl<'a, T: DecodeRef<'a>> DecodeRef<'a> for Option<T> {
        #[inline]
        fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
            if is_nil_atom(t.raw()) {
                Ok(None)
            } else {
                Ok(Some(T::decode_ref(t)?))
            }
        }
    }

    impl<T: Encode> Encode for Option<T> {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            match self {
                Some(v) => v.encode(b),
                None => b.produce(nil_atom()),
            }
        }
        #[inline]
        fn encode_owned(self, b: &mut TermBuilder) {
            match self {
                Some(v) => v.encode_owned(b),
                None => b.produce(nil_atom()),
            }
        }
    }

    /// The `nil` atom (first-party name -> untabled; bounded by the type).
    #[inline]
    fn nil_atom() -> Term {
        Term::atom(erly_symbols::Atom::known("nil"))
    }

    /// Walk a map term's key/value pairs (both the small sorted-map and large HAMT
    /// reprs), calling `f` per pair; a non-map term is `WrongType`.
    #[inline]
    fn walk_map_pairs(
        t: TermRef<'_>,
        mut f: impl FnMut(&Term, &Term) -> Result<(), ConvError>,
    ) -> Result<(), ConvError> {
        match t.raw().view() {
            ReprView::Map(sm) => {
                for (k, v) in sm.as_slice() {
                    f(k, v)?;
                }
                Ok(())
            }
            ReprView::HamtMap(h) => {
                for (k, v) in h.iter() {
                    f(k, v)?;
                }
                Ok(())
            }
            _ => Err(ConvError::wrong_type("map", t)),
        }
    }

    /// `HashMap<K, V>` <-> an Erlang map. Keys are decoded via `Decode` (any
    /// term, not just atoms, distinct from a struct's atom field names), so a
    /// map with `{X, Y}`-tuple keys decodes to `HashMap<(A, B), V>`. Encode builds
    /// the map through `map_from_pairs` (canonical sorted order, last value wins).
    impl<K: Decode + Eq + Hash, V: Decode> Decode for HashMap<K, V> {
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let mut out = HashMap::new();
            walk_map_pairs(t, |k, v| {
                let key = K::decode(TermRef::new(k)).map_err(ConvError::at_map_key)?;
                let value = V::decode(TermRef::new(v)).map_err(ConvError::at_map_value)?;
                out.insert(key, value);
                Ok(())
            })?;
            Ok(out)
        }
    }

    impl<K: Encode, V: Encode> Encode for HashMap<K, V> {
        fn encode(&self, b: &mut TermBuilder) {
            let pairs = self
                .iter()
                .map(|(k, v)| (encode_to_term(k), encode_to_term(v)))
                .collect();
            b.produce(Term::map_from_pairs(pairs))
        }

        fn encode_owned(self, b: &mut TermBuilder) {
            let pairs = self
                .into_iter()
                .map(|(k, v)| (encode_owned_to_term(k), encode_owned_to_term(v)))
                .collect();
            b.produce(Term::map_from_pairs(pairs))
        }
    }

    /// `BTreeMap<K, V>` <-> an Erlang map (the ordered-key sibling of the
    /// `HashMap` impl; same wire shape).
    impl<K: Decode + Ord, V: Decode> Decode for BTreeMap<K, V> {
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let mut out = BTreeMap::new();
            walk_map_pairs(t, |k, v| {
                let key = K::decode(TermRef::new(k)).map_err(ConvError::at_map_key)?;
                let value = V::decode(TermRef::new(v)).map_err(ConvError::at_map_value)?;
                out.insert(key, value);
                Ok(())
            })?;
            Ok(out)
        }
    }

    impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
        fn encode(&self, b: &mut TermBuilder) {
            let pairs = self
                .iter()
                .map(|(k, v)| (encode_to_term(k), encode_to_term(v)))
                .collect();
            b.produce(Term::map_from_pairs(pairs))
        }

        fn encode_owned(self, b: &mut TermBuilder) {
            let pairs = self
                .into_iter()
                .map(|(k, v)| (encode_owned_to_term(k), encode_owned_to_term(v)))
                .collect();
            b.produce(Term::map_from_pairs(pairs))
        }
    }

    // --- iodata (decode-only) ---------------------------------------------------

    /// An `iodata` decode target: a flattened byte buffer accepting a binary, a
    /// charlist, or an arbitrarily nested iolist.
    ///
    /// The OTP `iolist()` type permits a binary tail, so `[<<"a">> | <<"b">>]` is
    /// valid iodata. A non-binary improper tail (such as `[1 | 2]`), an integer
    /// outside `0..=255`, or any other element type is rejected as
    /// `WrongType { expected: "iodata" }`, matching the `badarg` a C NIF's
    /// `enif_inspect_iolist_as_binary` returns.
    ///
    /// This type is decode-only. Use [`Bytes`] when an API requires one binary
    /// rather than general iodata. Use [`IoData::as_slice`], [`AsRef<[u8]>`](AsRef),
    /// or dereferencing to inspect the flattened bytes. [`IoData::into_bytes`]
    /// turns the flattened buffer into an encodable binary without copying it;
    /// [`IoData::into_vec`] returns the ordinary Rust buffer instead. Maps and
    /// sets keyed by `IoData` accept borrowed byte slices for lookup through
    /// [`Borrow<[u8]>`](std::borrow::Borrow).
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct IoData(Vec<u8>);

    impl IoData {
        /// The flattened bytes.
        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            &self.0
        }
        /// Consume into the flattened `Vec<u8>`.
        #[inline]
        pub fn into_vec(self) -> Vec<u8> {
            self.0
        }

        /// Consume this decoded iodata as one owned BEAM binary value.
        ///
        /// This moves the already-flattened buffer without copying it. The
        /// returned [`Bytes`] can be encoded; `IoData` itself remains decode-only.
        #[inline]
        pub fn into_bytes(self) -> Bytes {
            Bytes(self.0)
        }
    }

    impl std::ops::Deref for IoData {
        type Target = [u8];

        #[inline]
        fn deref(&self) -> &[u8] {
            &self.0
        }
    }

    impl AsRef<[u8]> for IoData {
        #[inline]
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl std::borrow::Borrow<[u8]> for IoData {
        #[inline]
        fn borrow(&self) -> &[u8] {
            &self.0
        }
    }

    impl Decode for IoData {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let mut out = Vec::new();
            append_iodata(t.raw(), &mut out)?;
            Ok(IoData(out))
        }
    }

    /// Flatten `iodata` into `out`. Iterative with an explicit work-stack of list
    /// cursors, so a deeply nested iolist (`[[[...]]]`) grows the heap stack, never
    /// the native call stack -- the same bounded-traversal discipline the VM's own
    /// iolist BIFs follow.
    fn append_iodata(term: &Term, out: &mut Vec<u8>) -> Result<(), ConvError> {
        // Top level: a bare binary is iodata; otherwise it must be a list.
        match term.view() {
            ReprView::Binary(bytes) => {
                out.extend_from_slice(bytes);
                return Ok(());
            }
            ReprView::Nil | ReprView::Cons(_, _) => {}
            _ => return Err(ConvError::wrong_type("iodata", TermRef::new(term))),
        }
        // Keep the current list cursor outside the work stack. A flat list never
        // pushes a continuation and therefore needs no traversal allocation; only
        // nested heads defer their sibling tails. Popping resumes those tails
        // after each head subtree drains, so bytes remain in list order.
        let mut cursor = term;
        let mut stack: Vec<&Term> = Vec::new();
        loop {
            match cursor.view() {
                ReprView::Nil => {}
                // A binary in TAIL position is a permitted improper iolist tail.
                ReprView::Binary(bytes) => out.extend_from_slice(bytes),
                ReprView::Cons(head, tail) => {
                    match head.view() {
                        ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                        ReprView::Binary(bytes) => out.extend_from_slice(bytes),
                        // A nested iolist element: defer this tail, descend.
                        ReprView::Nil | ReprView::Cons(_, _) => {
                            stack.push(tail);
                            cursor = head;
                            continue;
                        }
                        _ => {
                            return Err(ConvError::wrong_type(
                                "iodata byte, binary, or nested list",
                                TermRef::new(head),
                            ));
                        }
                    }
                    cursor = tail;
                    continue;
                }
                // A non-binary, non-nil tail is an invalid (truncating) improper
                // iolist -- rejected, matching OTP's badarg.
                _ => {
                    return Err(ConvError::wrong_type(
                        "iodata list tail or binary",
                        TermRef::new(cursor),
                    ));
                }
            }

            match stack.pop() {
                Some(tail) => cursor = tail,
                None => return Ok(()),
            }
        }
    }

    // --- resource handles -------------------------------------------------------

    /// Decode a typed [`Resource<T>`] out of a resource term (`enif_get_resource`
    /// analog). Fails with `WrongType` if the term is not a resource, or if its
    /// backing type is not `Resource<T>` for this `T` (see
    /// `Resource::from_resource_ref` for the custom-`ErasedResource` caveat).
    ///
    /// The returned handle shares the term's allocation; it is not a copy (the
    /// handle is owned and ref-counted, which is why this is `Decode`, not
    /// `DecodeRef`).
    impl<T: ResourceState> Decode for Resource<T> {
        #[inline]
        fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
            let expected = format!("resource {}", std::any::type_name::<T>());
            let rref = t
                .raw()
                .as_resource()
                .ok_or_else(|| ConvError::wrong_type(expected.clone(), t))?;
            Resource::from_resource_ref(rref).map_err(|_| ConvError::wrong_type(expected, t))
        }
    }

    /// Encode a [`Resource<T>`] into an opaque resource term (`enif_make_resource`
    /// analog). The term shares the handle's allocation; when the last term / handle
    /// is collected the resource is dropped (or force-closed by the GC hook first).
    impl<T: ResourceState> Encode for Resource<T> {
        #[inline]
        fn encode(&self, b: &mut TermBuilder) {
            b.produce(Term::resource(self.as_resource_ref()))
        }
    }

    /// Runtime helpers the `#[derive(Decode, DecodeRef, Encode)]` expansion calls.
    /// Not a stable API -- the derive is the only intended caller, so a user crate
    /// needs only `dreamvm-nif` as a dependency (not `dreamvm-term`). Hidden from
    /// docs.
    #[doc(hidden)]
    pub mod __private {
        use super::{ConvError, Decode, DecodeRef, Encode, TermBuilder, TermRef};
        use dreamvm_term::ReprView;

        /// Backend-owned derive token selector.
        pub use crate::__dreamvm_nif_codec_boundary;
        /// Re-exported for `#[resource]` when the macro comes through a facade.
        pub use dreamvm_resources as resources;
        /// Re-exported so derive-generated code needs only `dreamvm-nif` as a dep.
        pub use dreamvm_term::Term;

        // --- encode helpers ---

        /// An untabled atom term from a first-party (compile-time) name.
        #[inline]
        pub fn atom(name: &str) -> Term {
            Term::atom(erly_symbols::Atom::known(name))
        }

        #[inline]
        pub fn tuple(elems: Vec<Term>) -> Term {
            Term::tuple(elems)
        }

        #[inline]
        pub fn map(pairs: Vec<(Term, Term)>) -> Term {
            Term::map_from_pairs(pairs)
        }

        /// Encode a value to a bare term (derive-internal composition seam).
        #[inline]
        pub fn encode<T: Encode + ?Sized>(v: &T) -> Term {
            let mut b = TermBuilder::new();
            v.encode(&mut b);
            b.finish()
        }

        /// Encode an owned value to a bare term, preserving owned handoff through
        /// derive-generated containers.
        #[inline]
        pub fn encode_owned<T: Encode>(v: T) -> Term {
            super::encode_owned_to_term(v)
        }

        // --- inspect sentinels (E3) ---

        /// The `'$redacted'` field sentinel (emitted by the `Inspect` derive for an
        /// `#[inspect(redact)]` field).
        #[inline]
        pub fn redacted() -> Term {
            atom("$redacted")
        }

        /// The `'$opaque'` fallback sentinel: a process state that does not derive
        /// `Inspect` renders as this atom at the get_state boundary (the default of
        /// the service's `inspect_state` render hook).
        #[inline]
        pub fn opaque() -> Term {
            atom("$opaque")
        }

        // --- decode helpers ---

        /// Content-compare a term's atom name (borrowing, no table interaction).
        #[inline]
        fn atom_name_is(t: &Term, name: &str) -> bool {
            t.as_atom()
                .map(|a| a.atom().as_str() == name)
                .unwrap_or(false)
        }

        /// The atom name of a term, if it is an atom (borrowed `&str`). Used for
        /// enum unit-variant tags.
        #[inline]
        pub fn tag_name(t: &Term) -> Option<&str> {
            t.as_atom().map(|a| a.atom().as_str())
        }

        /// The tag atom of a `{tag, ..}` tuple, if `t` is a tuple whose first
        /// element is an atom. Used for enum tuple/struct-variant dispatch.
        #[inline]
        pub fn tuple_tag(t: &Term) -> Option<&str> {
            t.as_tuple()
                .and_then(|e| e.first())
                .and_then(|f| f.as_atom())
                .map(|a| a.atom().as_str())
        }

        /// Look up a map value by field name, comparing keys by atom **content**
        /// (alloc-free, atom-table-free). Covers both the small sorted-map and the
        /// large HAMT reprs.
        #[inline]
        pub fn map_get<'a>(map: &'a Term, name: &str) -> Option<&'a Term> {
            match map.view() {
                ReprView::Map(sm) => sm
                    .as_slice()
                    .iter()
                    .find(|(k, _)| atom_name_is(k, name))
                    .map(|(_, v)| v),
                ReprView::HamtMap(h) => h
                    .iter()
                    .find(|(k, _)| atom_name_is(k, name))
                    .map(|(_, v)| v),
                _ => None,
            }
        }

        /// Validate the map shape used by a derived struct or named enum payload.
        /// Struct keys are field names, so every source key must be an atom.
        #[inline]
        pub fn validate_struct_map(map: &Term) -> Result<(), ConvError> {
            let non_atom_key = match map.view() {
                ReprView::Map(sm) => sm
                    .as_slice()
                    .iter()
                    .find_map(|(key, _)| (!key.is_atom()).then_some(key)),
                ReprView::HamtMap(h) => h
                    .iter()
                    .find_map(|(key, _)| (!key.is_atom()).then_some(key)),
                _ => return Err(ConvError::wrong_type("map", TermRef::new(map))),
            };

            match non_atom_key {
                Some(key) => Err(ConvError::non_atom_key(TermRef::new(key))),
                None => Ok(()),
            }
        }

        /// Decode a required map field (owned).
        #[inline]
        pub fn map_field<T: Decode>(map: &Term, name: &'static str) -> Result<T, ConvError> {
            let v =
                map_get(map, name).ok_or_else(|| ConvError::missing_key(name).at_field(name))?;
            T::decode(TermRef::new(v)).map_err(|error| error.at_field(name))
        }

        /// Decode a map field, falling back to `Default` when the key is absent
        /// (`#[term(default)]`).
        #[inline]
        pub fn map_field_or_default<T: Decode + Default>(
            map: &Term,
            name: &'static str,
        ) -> Result<T, ConvError> {
            match map_get(map, name) {
                Some(v) => T::decode(TermRef::new(v)).map_err(|error| error.at_field(name)),
                None => Ok(T::default()),
            }
        }

        /// Decode an OPTIONAL map field (`Option<T>` -- the field-addition
        /// mechanism): an absent key is `None`, a present key decodes its INNER
        /// `T`. `T` here is the inner type; the derive infers it from the field's
        /// `Option<T>`.
        #[inline]
        pub fn map_field_optional<T: Decode>(
            map: &Term,
            name: &'static str,
        ) -> Result<Option<T>, ConvError> {
            match map_get(map, name) {
                Some(v) => T::decode(TermRef::new(v))
                    .map(Some)
                    .map_err(|error| error.at_field(name)),
                None => Ok(None),
            }
        }

        // --- borrowed (DecodeRef) counterparts of the map/tuple helpers ---
        //
        // Same lookups, threading the term's backing lifetime `'a` through so the
        // decoded borrow aliases it. Split from the owned helpers rather than made
        // generic over the trait because `Decode` and `DecodeRef<'a>` have
        // different method signatures.

        /// Decode a required map field by borrowing (`DecodeRef`).
        #[inline]
        pub fn map_field_ref<'a, T: DecodeRef<'a>>(
            map: &'a Term,
            name: &'static str,
        ) -> Result<T, ConvError> {
            let v =
                map_get(map, name).ok_or_else(|| ConvError::missing_key(name).at_field(name))?;
            T::decode_ref(TermRef::new(v)).map_err(|error| error.at_field(name))
        }

        /// Decode a `#[term(default)]` map field by borrowing, defaulting on absent.
        #[inline]
        pub fn map_field_or_default_ref<'a, T: DecodeRef<'a> + Default>(
            map: &'a Term,
            name: &'static str,
        ) -> Result<T, ConvError> {
            match map_get(map, name) {
                Some(v) => T::decode_ref(TermRef::new(v)).map_err(|error| error.at_field(name)),
                None => Ok(T::default()),
            }
        }

        /// Decode an optional map field by borrowing (`Option<T>` tolerance).
        #[inline]
        pub fn map_field_optional_ref<'a, T: DecodeRef<'a>>(
            map: &'a Term,
            name: &'static str,
        ) -> Result<Option<T>, ConvError> {
            match map_get(map, name) {
                Some(v) => T::decode_ref(TermRef::new(v))
                    .map(Some)
                    .map_err(|error| error.at_field(name)),
                None => Ok(None),
            }
        }

        /// Borrow a term's tuple elements, requiring an exact arity.
        #[inline]
        pub fn tuple_of_arity(t: &Term, arity: usize) -> Result<&[Term], ConvError> {
            match t.as_tuple() {
                Some(elems) if elems.len() == arity => Ok(elems),
                _ => Err(ConvError::wrong_type(
                    format!("tuple with {arity} elements"),
                    TermRef::new(t),
                )),
            }
        }

        /// Decode the `i`th element of a borrowed tuple slice (owned).
        #[inline]
        pub fn elem<T: Decode>(elems: &[Term], i: usize) -> Result<T, ConvError> {
            T::decode(TermRef::new(&elems[i])).map_err(|error| error.at_index(i))
        }

        /// Decode the `i`th element of a borrowed tuple slice (`DecodeRef`),
        /// aliasing the slice's backing lifetime.
        #[inline]
        pub fn elem_ref<'a, T: DecodeRef<'a>>(elems: &'a [Term], i: usize) -> Result<T, ConvError> {
            T::decode_ref(TermRef::new(&elems[i])).map_err(|error| error.at_index(i))
        }

        /// Build an enum mismatch from the generated set of accepted variants.
        #[inline]
        pub fn unknown_variant(term: &Term, expected: &[&'static str]) -> ConvError {
            ConvError::unknown_variant(expected, TermRef::new(term))
        }

        /// Build a tagged-tuple mismatch without exposing the packed term type.
        #[inline]
        pub fn wrong_tag(term: &Term, expected: &'static str) -> ConvError {
            ConvError::wrong_type(
                format!("tuple tagged atom {expected:?}"),
                TermRef::new(term),
            )
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use legacy::*;
