//! Source-free semantic term documents and incremental projection sessions.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_bif_traits::{NifCallTermDocument, TermDocumentCapacityRequest};
use dreamvm_term::{
    BuiltTerm, OwnedTerm, OwnedTermVisitCursorCapacityRejection, RegionSetTermBuildRejection,
};
use erly_symbols::Atom;

use crate::encode::{EncodeContext, contain_selected_encode_panic, encode_nif_call_term};
use crate::traits::Encode;

const SEMANTIC_TERM_DOCUMENT_SLICE_WORK: usize = 256;
const SEMANTIC_TERM_DOCUMENT_MAX_WORK: usize = 16 * 1024 * 1024;

/// One source-free canonical term document.
///
/// This carrier owns only immutable host data and canonical identities. It
/// contains no process word, RegionSet, heap owner, or runtime capability.
/// Equality, ordering, hashing, and selected encoding compare the represented
/// BEAM value rather than the document's physical layout.
#[derive(Clone)]
#[doc(hidden)]
pub struct SemanticTermDocument(pub(crate) NifCallTermDocument);

impl SemanticTermDocument {
    fn from_projected(document: dreamvm_bif_traits::TermDocument) -> Self {
        let node = document.root();
        Self(dreamvm_bif_traits::NifCallTermDocument::Bounded {
            document: Arc::new(document),
            node,
        })
    }
}

impl std::fmt::Debug for SemanticTermDocument {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SemanticTermDocument")
            .field("kind", &self.0.kind_name())
            .finish_non_exhaustive()
    }
}

impl PartialEq for SemanticTermDocument {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for SemanticTermDocument {}

impl PartialOrd for SemanticTermDocument {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemanticTermDocument {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl std::hash::Hash for SemanticTermDocument {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0, state);
    }
}

impl From<Atom> for SemanticTermDocument {
    fn from(atom: Atom) -> Self {
        Self(dreamvm_bif_traits::NifCallTermDocument::Atom(atom))
    }
}

impl Encode for SemanticTermDocument {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        encode_nif_call_term(&self.0, context)
    }
}

/// Exact selected owner retained while a semantic document is built.
#[must_use = "a semantic-document source must be consumed or explicitly retired"]
#[doc(hidden)]
pub struct SemanticTermDocumentSource {
    source: Option<OwnedTerm>,
}

impl std::fmt::Debug for SemanticTermDocumentSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SemanticTermDocumentSource")
            .finish_non_exhaustive()
    }
}

impl SemanticTermDocumentSource {
    /// Wrap one exact owner without projecting or inspecting it.
    pub fn from_owned(source: OwnedTerm) -> Self {
        Self {
            source: Some(source),
        }
    }

    /// Recover the exact retained owner.
    pub fn into_owned(mut self) -> OwnedTerm {
        self.take_source()
    }

    fn take_source(&mut self) -> OwnedTerm {
        self.source
            .take()
            .expect("semantic-document source consumed once")
    }

    /// Retire the exact retained owner while containing destructor incidents.
    ///
    /// # Errors
    ///
    /// Returns an incident marker when destroying the owner panics. The panic
    /// and its payload remain contained.
    pub fn retire(mut self) -> Result<(), SemanticTermDocumentRetirementIncident> {
        let source = self.take_source();
        match catch_unwind(AssertUnwindSafe(|| drop(source))) {
            Ok(()) => Ok(()),
            Err(incident) => {
                contain_selected_encode_panic(incident);
                Err(SemanticTermDocumentRetirementIncident)
            }
        }
    }
}

impl Drop for SemanticTermDocumentSource {
    fn drop(&mut self) {
        if let Some(source) = self.source.take()
            && let Err(incident) = catch_unwind(AssertUnwindSafe(|| drop(source)))
        {
            contain_selected_encode_panic(incident);
        }
    }
}

/// A contained owner-destructor incident during semantic-document retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SemanticTermDocumentRetirementIncident;

/// Why a bounded selected semantic-document session terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SemanticTermDocumentRejection {
    /// The fixed total semantic-work bound was exhausted.
    WorkLimit,
    /// The canonical document session rejected the source.
    Session(dreamvm_bif_traits::TermDocumentSessionRejection),
}

/// Failed cursor-capacity preparation retaining the exact session.
#[must_use = "capacity failure retains the semantic-document session"]
#[doc(hidden)]
pub struct SemanticTermDocumentCapacityFailure {
    /// Exact move-only continuation.
    pub session: SemanticTermDocumentSession,
    /// Typed capacity rejection.
    pub rejection: OwnedTermVisitCursorCapacityRejection,
}

/// Move-only bounded projection of one owned term into a source-free document.
#[must_use = "a semantic-document session must resume, finish, or recover its source"]
#[doc(hidden)]
pub struct SemanticTermDocumentSession {
    session: Option<dreamvm_bif_traits::TermDocumentSession>,
    work_remaining: usize,
}

impl std::fmt::Debug for SemanticTermDocumentSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SemanticTermDocumentSession")
            .field("work_remaining", &self.work_remaining)
            .finish_non_exhaustive()
    }
}

impl SemanticTermDocumentSession {
    /// Retain one exact owned source without inspecting it.
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            session: Some(dreamvm_bif_traits::TermDocumentSession::new(source)),
            work_remaining: SEMANTIC_TERM_DOCUMENT_MAX_WORK,
        }
    }

    pub(crate) fn from_session(
        session: dreamvm_bif_traits::TermDocumentSession,
        work_remaining: usize,
    ) -> Self {
        Self {
            session: Some(session),
            work_remaining,
        }
    }

    /// Recover the exact source retained by this session.
    pub fn into_source(mut self) -> SemanticTermDocumentSource {
        let source = self.take_session().into_source();
        SemanticTermDocumentSource::from_owned(source)
    }

    fn take_session(&mut self) -> dreamvm_bif_traits::TermDocumentSession {
        self.session
            .take()
            .expect("semantic-document session consumed once")
    }

    /// Grow the opaque traversal stack between bounded source reads.
    ///
    /// # Errors
    ///
    /// Returns the exact session with a typed rejection when the requested
    /// capacity cannot be reserved or the lower cursor is terminal.
    #[allow(clippy::result_large_err)] // boxing would make exact recovery itself fallible
    pub fn reserve_cursor_capacity(
        mut self,
        required: usize,
    ) -> Result<Self, SemanticTermDocumentCapacityFailure> {
        let session = self.take_session();
        match session.reserve_cursor_capacity(required) {
            Ok(session) => {
                self.session = Some(session);
                Ok(self)
            }
            Err(failure) => Err(SemanticTermDocumentCapacityFailure {
                session: Self::from_session(failure.session, self.work_remaining),
                rejection: failure.rejection,
            }),
        }
    }

    /// Attempt to advance by one fixed positive semantic-work slice.
    ///
    /// Capacity requests and an already exhausted total-work bound can return
    /// without charging source work.
    pub fn resume(mut self) -> SemanticTermDocumentProgress {
        let session = self.take_session();
        if self.work_remaining == 0 {
            return SemanticTermDocumentProgress::Failed {
                source: SemanticTermDocumentSource::from_owned(session.into_source()),
                rejection: SemanticTermDocumentRejection::WorkLimit,
                work_charged: 0,
            };
        }
        let budget = self.work_remaining.min(SEMANTIC_TERM_DOCUMENT_SLICE_WORK);
        match session.resume(budget) {
            dreamvm_bif_traits::TermDocumentProgress::Pending {
                session,
                work_charged,
            } => SemanticTermDocumentProgress::Pending {
                session: Self::from_session(
                    session,
                    self.work_remaining.saturating_sub(work_charged),
                ),
                work_charged,
            },
            dreamvm_bif_traits::TermDocumentProgress::NeedCapacity {
                session,
                request,
                work_charged,
            } => SemanticTermDocumentProgress::NeedCapacity {
                session: Self::from_session(
                    session,
                    self.work_remaining.saturating_sub(work_charged),
                ),
                request,
                work_charged,
            },
            dreamvm_bif_traits::TermDocumentProgress::Ready {
                source,
                document,
                work_charged,
            } => SemanticTermDocumentProgress::Ready {
                source: SemanticTermDocumentSource::from_owned(source),
                document: SemanticTermDocument::from_projected(document),
                work_charged,
            },
            dreamvm_bif_traits::TermDocumentProgress::Failed {
                source,
                rejection,
                work_charged,
            } => SemanticTermDocumentProgress::Failed {
                source: SemanticTermDocumentSource::from_owned(source),
                rejection: SemanticTermDocumentRejection::Session(rejection),
                work_charged,
            },
        }
    }
}

impl Drop for SemanticTermDocumentSession {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            drop(SemanticTermDocumentSource::from_owned(
                session.into_source(),
            ));
        }
    }
}

/// Progress from one bounded semantic-document slice.
#[must_use = "semantic-document progress must be resumed or settled"]
#[doc(hidden)]
pub enum SemanticTermDocumentProgress {
    /// More source projection work remains.
    Pending {
        /// Exact move-only continuation.
        session: SemanticTermDocumentSession,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Host-only traversal or semantic storage must grow before retry.
    NeedCapacity {
        /// Exact move-only continuation.
        session: SemanticTermDocumentSession,
        /// Exact capacity request.
        request: TermDocumentCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// The source-free semantic document is complete.
    Ready {
        /// Exact retained source.
        source: SemanticTermDocumentSource,
        /// Canonical source-free semantic value.
        document: SemanticTermDocument,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Projection or construction failed.
    Failed {
        /// Exact retained source.
        source: SemanticTermDocumentSource,
        /// Typed rejection.
        rejection: SemanticTermDocumentRejection,
        /// Work charged before rejection.
        work_charged: usize,
    },
}

/// Convenience alias for [`SemanticTermDocumentRejection`].
pub type SemanticTermDocumentError = SemanticTermDocumentRejection;

/// Convenience alias for [`SemanticTermDocumentSource`].
pub type SemanticTermDocumentGuard = SemanticTermDocumentSource;
