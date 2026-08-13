//! Magic-reference payloads -- the opaque program a compiled object hangs off a
//! real `reference()`.
//!
//! OTP's `ets:match_spec_compile/1`, `re:compile/1`, and
//! `binary:compile_pattern/1` return MAGIC REFERENCES: terms for which
//! `is_reference/1` is `true`, that order/compare/print as ordinary refs, but
//! carry a NIF-internal program (a compiled match-spec, a compiled regex, a
//! compiled Aho-Corasick pattern). OTP implements them as a `_TAG_HEADER_REF`
//! ref plus an associated magic binary (`erts_mk_magic_ref`,
//! `erts/emulator/beam/erl_db.c` / `erl_bif_binary.c`).
//!
//! DREAM models the association directly: a magic ref is a boxed `Ref` whose
//! payload also carries an `Arc<dyn Any + Send + Sync>` -- the compiled program.
//! The ref's `erly_symbols::Ref` identity drives every observable (is_reference,
//! ordering, hashing, printing, ETF encode); the program rides along, opaque,
//! and is dropped with the term unless that payload explicitly publishes a
//! weak same-VM recovery association. The consumer BIF downcasts the payload
//! back to its concrete program type.
//!
//! Per ADR 0013 section 3 (magic refs folded into the narrow-`Term` redesign).
//! The in-term payload slot is chosen over the ADR's alternative `Ref ->
//! program` side table because it is leak-free (the program frees with the last
//! magic ref that carries it) and needs no foundation-tier global mutable state.
//! Most compiled-program payloads therefore become ordinary, payloadless
//! references after an ETF, textual, or cross-VM transfer boundary. Same-VM
//! transfer preserves the exact payload. Foreign transfer publishes the
//! payload's optional weak source-recovery association only after the complete
//! destination candidate validates, then sends an ordinary reference. Sending
//! that reference back through ETF may recover the payload while the original
//! source allocation remains live. Direct inbound transfer deliberately keeps
//! an already External reference External and does not perform recovery.
//! Rustler resource payloads are the deliberate recoverable exception: their
//! owning VM supplies the weak service, so encoded bytes and foreign terms
//! never become owners.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use crate::Ref;

/// Failure while exposing a magic reference through a representation from
/// which this VM may later recover its opaque payload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MagicReferenceSaveError {
    /// The payload was paired with a reference other than its stable identity.
    IdentityMismatch,
    /// Another live payload already owns the same reference identity.
    IdentityCollision,
}

impl fmt::Display for MagicReferenceSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdentityMismatch => {
                formatter.write_str("magic payload does not own this reference identity")
            }
            Self::IdentityCollision => {
                formatter.write_str("magic reference identity is already owned")
            }
        }
    }
}

impl std::error::Error for MagicReferenceSaveError {}

/// VM-owned weak recovery service for payload-bearing references.
///
/// The identity domain retains only a [`Weak`] trait object. Consequently,
/// serialized reference bytes never retain either the service or its payload.
#[doc(hidden)]
pub trait MagicReferenceRecovery: Send + Sync {
    /// Recover a currently live payload for this exact VM-local reference.
    fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload>;
}

type MagicReferenceSaveHook =
    fn(&Arc<dyn Any + Send + Sync>, &Ref) -> Result<(), MagicReferenceSaveError>;

/// The opaque compiled program a magic reference carries.
///
/// A type-erased `Arc` over the concrete program (`CompiledRegex`,
/// `CompiledPattern`, a compiled match-spec, ...). `Send + Sync` so a magic ref
/// is as movable across schedulers as any other `Term`. Cloning is an `Arc`
/// refcount bump; the program frees when the last magic ref carrying it drops.
#[derive(Clone)]
pub struct MagicPayload {
    opaque: Arc<dyn Any + Send + Sync>,
    save_hook: Option<MagicReferenceSaveHook>,
}

impl MagicPayload {
    /// Wrap a concrete compiled program as an opaque magic payload.
    pub fn new<T: Any + Send + Sync>(program: Arc<T>) -> Self {
        Self {
            opaque: program,
            save_hook: None,
        }
    }

    /// Wrap a payload that must publish a weak same-VM recovery association
    /// when its reference identity is serialized.
    #[doc(hidden)]
    pub fn with_save_hook<T: Any + Send + Sync>(
        program: Arc<T>,
        save_hook: MagicReferenceSaveHook,
    ) -> Self {
        Self {
            opaque: program,
            save_hook: Some(save_hook),
        }
    }

    /// Publish this payload's weak recovery association, when it has one.
    #[doc(hidden)]
    pub fn save_reference(&self, reference: &Ref) -> Result<(), MagicReferenceSaveError> {
        match self.save_hook {
            Some(save) => save(&self.opaque, reference),
            None => Ok(()),
        }
    }

    /// Whether two payload shells retain the exact same program and save hook.
    ///
    /// Transfer uses this only as a release-build invariant that its borrowed
    /// preparation census and consuming traversal paired the same magic locus.
    pub(crate) fn same_shell(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.opaque, &other.opaque)
            && match (self.save_hook, other.save_hook) {
                (None, None) => true,
                (Some(left), Some(right)) => std::ptr::fn_addr_eq(left, right),
                _ => false,
            }
    }

    /// Borrow the program as `&T`, or `None` if it is not a `T`.
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.opaque.downcast_ref::<T>()
    }

    /// Clone out the program's `Arc<T>`, or `None` if it is not a `T`. The clone
    /// is an `Arc` refcount bump; the returned handle keeps the program alive
    /// independent of the magic ref it came from.
    pub fn downcast_arc<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.opaque).downcast::<T>().ok()
    }
}

impl fmt::Debug for MagicPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The program is opaque (a NIF-internal handle in OTP terms); never try
        // to render it.
        f.write_str("MagicPayload(<opaque>)")
    }
}
