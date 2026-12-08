//! Typed calls from Rust into BEAM modules (`#[beam_module]`).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdRef, ColdResourceTable, SharedColdResourceTable,
};
use dreamvm_core_heap::region::{OverflowScratch, RegionOwner, YoungMark};
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, AtomTable, NodeIdentityTable, RawWord};
use erly_symbols::Atom;
use num_bigint::BigInt;

use crate::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, DecodeFailure, EvalArgs, HeapMutSink,
    INLINE_EVAL_ARITY, OwnedTerm, TermSink, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab_with_node,
};
use crate::types::BeamException;

/// Why a typed import did not produce its value.
#[derive(Debug)]
pub enum ImportError<E = core::convert::Infallible> {
    /// The target `M:F/A` is not exported.
    Undef {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The imported MFA raised an uncaught BEAM exception.
    Raised(BeamException),
    /// The caller-supplied timeout elapsed before a reply arrived.
    Timeout,
    /// The runtime does not include a BEAM execution engine (`beam-core`, `beam-std`, or `full`).
    Unavailable,
    /// Encoding an import argument failed.
    Encode(CoreEncodeError),
    /// Decoding the import reply failed without source term context.
    Decode(CoreDecodeError),
    /// Decoding the returned BEAM term failed; retains the exact [`OwnedTerm`] and field path.
    ResultDecode(DecodeFailure),
    /// The imported MFA returned `{error, E}` matching its declared domain error type.
    Domain(E),
    /// The call could not be dispatched onto the VM.
    Dispatch {
        /// Underlying runtime dispatch error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A prepared import was handed to a VM other than its origin.
    ForeignVm,
    /// The VM stopped before the imported call completed.
    VmStopped,
    /// The host blocking worker pool could not start or panicked while driving the import.
    WorkerUnavailable(String),
    /// The runtime returned an invalid reply envelope.
    InvalidReply,
}

impl<E: std::fmt::Debug> std::fmt::Display for ImportError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => write!(f, "undef: {module}:{function}/{arity} is not exported"),
            Self::Raised(exception) => write!(f, "import raised {exception}"),
            Self::Timeout => f.write_str("import timed out"),
            Self::Unavailable => f.write_str(
                "import requires a BEAM-enabled runtime (enable dreamvm feature \"beam-core\", \"beam-std\", or \"full\")",
            ),
            Self::Encode(err) => write!(f, "import argument encode failed: {err}"),
            Self::Decode(err) => write!(f, "import reply decode failed: {err}"),
            Self::ResultDecode(failure) => write!(f, "import reply decode failed: {failure}"),
            Self::Domain(err) => write!(f, "import returned error: {err:?}"),
            Self::Dispatch { source } => write!(f, "import dispatch failed: {source}"),
            Self::ForeignVm => f.write_str("prepared import belongs to a different VM"),
            Self::VmStopped => f.write_str("VM stopped before import completed"),
            Self::WorkerUnavailable(detail) => {
                write!(f, "import worker unavailable: {detail}")
            }
            Self::InvalidReply => f.write_str("invalid import reply"),
        }
    }
}

impl<E: std::fmt::Debug + 'static> std::error::Error for ImportError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(exception) => Some(exception),
            Self::Encode(err) => Some(err),
            Self::Decode(err) => Some(err),
            Self::ResultDecode(failure) => Some(failure),
            Self::Dispatch { source } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl<E> ImportError<E> {
    /// Borrow the raised [`BeamException`] when this error is [`Self::Raised`].
    #[must_use]
    pub const fn exception(&self) -> Option<&BeamException> {
        match self {
            Self::Raised(exc) => Some(exc),
            _ => None,
        }
    }

    /// Borrow the structured [`OwnedTerm`] exception reason
    /// when this error is [`Self::Raised`].
    #[must_use]
    pub const fn exception_reason(&self) -> Option<&OwnedTerm> {
        match self {
            Self::Raised(exc) => Some(&exc.reason),
            _ => None,
        }
    }

    /// Borrow the source-preserving [`DecodeFailure`] when this error is [`Self::ResultDecode`].
    #[must_use]
    pub const fn decode_failure(&self) -> Option<&DecodeFailure> {
        match self {
            Self::ResultDecode(failure) => Some(failure),
            _ => None,
        }
    }

    /// Borrow the preserved raw return [`OwnedTerm`] when decoding the reply failed.
    #[must_use]
    pub const fn raw_return_term(&self) -> Option<&OwnedTerm> {
        match self {
            Self::ResultDecode(failure) => Some(&failure.raw_term),
            _ => None,
        }
    }

    /// Borrow the decoded domain error payload `E` when this error is [`Self::Domain`].
    #[must_use]
    pub const fn domain_error(&self) -> Option<&E> {
        match self {
            Self::Domain(err) => Some(err),
            _ => None,
        }
    }
}

impl ImportError<core::convert::Infallible> {
    /// Lift a boundary-only `ImportError` into `ImportError<E>`.
    #[doc(hidden)]
    #[must_use]
    pub fn into_domain<E>(self) -> ImportError<E> {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => ImportError::Undef {
                module,
                function,
                arity,
            },
            Self::Raised(exc) => ImportError::Raised(exc),
            Self::Timeout => ImportError::Timeout,
            Self::Unavailable => ImportError::Unavailable,
            Self::Encode(e) => ImportError::Encode(e),
            Self::Decode(e) => ImportError::Decode(e),
            Self::ResultDecode(f) => ImportError::ResultDecode(f),
            Self::Domain(never) => match never {},
            Self::Dispatch { source } => ImportError::Dispatch { source },
            Self::ForeignVm => ImportError::ForeignVm,
            Self::VmStopped => ImportError::VmStopped,
            Self::WorkerUnavailable(detail) => ImportError::WorkerUnavailable(detail),
            Self::InvalidReply => ImportError::InvalidReply,
        }
    }
}

/// Compile-time `(module, function, arity)` import declaration emitted by `#[beam_module]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BeamModuleImportDeclaration {
    /// Target module name (`"Elixir.Foo"` or lowercase Erlang atom).
    pub module: &'static str,
    /// Target function name.
    pub function: &'static str,
    /// Target arity.
    pub arity: u32,
}

inventory::collect!(BeamModuleImportDeclaration);

/// Iterate every link-time [`BeamModuleImportDeclaration`] emitted by `#[beam_module]`.
pub fn registered_beam_module_imports() -> impl Iterator<Item = &'static BeamModuleImportDeclaration>
{
    inventory::iter::<BeamModuleImportDeclaration>.into_iter()
}

/// Why a declared `#[beam_module]` import failed export verification against a VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeamExportMismatch {
    /// Target module is neither loaded nor on the VM's code path, and no linked
    /// BIF provides `module:function/arity`.
    MissingModule {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Declared arity.
        arity: u32,
    },
    /// Target module is present and exports `function` at other arities, not `expected_arity`.
    ArityMismatch {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Arity declared in Rust `#[beam_module]`.
        expected_arity: u32,
        /// Sorted arities actually exported by the loaded BEAM module / BIF table.
        available_arities: Vec<u32>,
    },
    /// Target module is loaded, and `function` is not exported at any arity.
    MissingExport {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Declared arity.
        arity: u32,
    },
    /// The VM's code path has a `.beam` file for the target module, but the file
    /// does not parse or defines a different module.
    InvalidModule {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Declared arity.
        arity: u32,
        /// Code path location of the `.beam` file.
        path: String,
        /// Why the file is not that module.
        detail: String,
    },
}

impl std::fmt::Display for BeamExportMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingModule {
                module,
                function,
                arity,
            } => write!(
                f,
                "module `{module}` (required by import `{module}:{function}/{arity}`) is not loaded"
            ),
            Self::ArityMismatch {
                module,
                function,
                expected_arity,
                available_arities,
            } => write!(
                f,
                "export `{module}:{function}/{expected_arity}` arity mismatch (exported arities: {available_arities:?})"
            ),
            Self::MissingExport {
                module,
                function,
                arity,
            } => write!(f, "export `{module}:{function}/{arity}` is missing"),
            Self::InvalidModule {
                module,
                function,
                arity,
                path,
                detail,
            } => write!(
                f,
                "module `{module}` (required by import `{module}:{function}/{arity}`) has an invalid `.beam` at {path}: {detail}"
            ),
        }
    }
}

/// Structured error returned by `verify_beam_module_exports` when one or more
/// `#[beam_module]` import declarations fail validation against `CodeServer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeamExportVerificationError {
    /// Every mismatched or missing export found during verification.
    pub mismatches: Vec<BeamExportMismatch>,
}

impl BeamExportVerificationError {
    /// Construct from a non-empty list of export mismatches.
    #[must_use]
    pub const fn new(mismatches: Vec<BeamExportMismatch>) -> Self {
        Self { mismatches }
    }

    /// Borrow all reported mismatches.
    #[inline]
    #[must_use]
    pub fn mismatches(&self) -> &[BeamExportMismatch] {
        &self.mismatches
    }
}

impl std::fmt::Display for BeamExportVerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "beam_module export verification failed ({} mismatch{}): ",
            self.mismatches.len(),
            if self.mismatches.len() == 1 { "" } else { "es" }
        )?;
        for (idx, m) in self.mismatches.iter().enumerate() {
            if idx > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{m}")?;
        }
        Ok(())
    }
}

impl std::error::Error for BeamExportVerificationError {}

/// Self-contained reply slab returned by an import host together with the VM
/// tables needed to decode atoms, resources, and identities.
pub struct ImportReply {
    /// Detached reply term slab.
    pub slab: DetachedTermSlab,
    /// Target VM atom table.
    pub atoms: Arc<AtomTable>,
    /// Optional target VM shared cold resource table.
    pub resources: Option<Arc<SharedColdResourceTable>>,
    /// Optional target VM node identity table.
    pub nodes: Option<Arc<NodeIdentityTable>>,
    /// Target VM local node atom.
    pub local_node: Atom,
    /// Target VM creation number.
    pub creation: u32,
}

impl ImportReply {
    /// Convert this reply into a self-contained [`OwnedTerm`] retaining all VM tables
    /// without copying the underlying [`DetachedTermSlab`].
    #[must_use]
    pub fn into_owned_term(self) -> OwnedTerm {
        OwnedTerm::from_vm_slab(
            self.slab,
            self.atoms,
            self.resources,
            self.nodes,
            self.local_node,
            self.creation,
        )
    }
}

impl std::fmt::Debug for ImportReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportReply")
            .field("local_node", &self.local_node)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

/// Decode a typed return value `R` from an [`ImportReply`], preserving the exact
/// [`OwnedTerm`] and field/index path in [`ImportError::ResultDecode`] on failure.
///
/// # Errors
///
/// Returns [`ImportError::ResultDecode`] if the reply term does not match `R`.
#[doc(hidden)]
pub fn decode_import_reply<R>(reply: ImportReply) -> Result<R, ImportError>
where
    R: for<'a> BeamDecode<'a>,
{
    let outcome = {
        let scratch = TurnByteScratch::new();
        reply.slab.with_turn_read(&[], |read, root| {
            let mut dec = TurnDecoder::new(read, &reply.atoms, &scratch)
                .with_local_node(&reply.local_node, reply.creation)
                .with_vm_arcs(&reply.atoms, reply.resources.as_ref(), reply.nodes.as_ref());
            if let Some(ref res) = reply.resources {
                dec = dec.with_shared_cold_table(res.as_ref());
            }
            if let Some(ref nodes) = reply.nodes {
                dec = dec.with_node_table(nodes.as_ref());
            }
            match R::decode_beam(&dec, root) {
                Ok(val) => Ok(val),
                Err(error) => {
                    let (path, observed) = dec.take_err_summary(root, &error);
                    Err((path, observed, error))
                }
            }
        })
    };
    match outcome {
        Ok(val) => Ok(val),
        Err((path, observed, error)) => Err(ImportError::ResultDecode(DecodeFailure {
            raw_term: reply.into_owned_term(),
            path,
            observed,
            error,
        })),
    }
}

/// Decode a `{ok, T} | {error, E}` BEAM result envelope from an [`ImportReply`]:
/// - `{ok, T}` decodes `T` (`Ok(val)`),
/// - `{error, E}` decodes `E` (`Err(ImportError::Domain(err))`), and
/// - any non-matching envelope or payload decode failure returns
///   `Err(ImportError::ResultDecode(DecodeFailure))` retaining the exact [`OwnedTerm`].
///
/// # Errors
///
/// Returns [`ImportError::Domain`] on `{error, E}` or [`ImportError::ResultDecode`]
/// when the envelope or payload does not match `(T, E)`.
#[doc(hidden)]
pub fn decode_import_result_reply<T, E>(reply: ImportReply) -> Result<T, ImportError<E>>
where
    T: for<'a> BeamDecode<'a>,
    E: for<'a> BeamDecode<'a>,
{
    enum RawOutcome<T, E> {
        Ok(T),
        Domain(E),
        Mismatch(String, String, CoreDecodeError),
    }
    let outcome = {
        let scratch = TurnByteScratch::new();
        reply.slab.with_turn_read(&[], |read, root| {
            let mut dec = TurnDecoder::new(read, &reply.atoms, &scratch)
                .with_local_node(&reply.local_node, reply.creation)
                .with_vm_arcs(&reply.atoms, reply.resources.as_ref(), reply.nodes.as_ref());
            if let Some(ref res) = reply.resources {
                dec = dec.with_shared_cold_table(res.as_ref());
            }
            if let Some(ref nodes) = reply.nodes {
                dec = dec.with_node_table(nodes.as_ref());
            }
            if read.tuple_arity(root) != Some(2) {
                let err = CoreDecodeError::WrongType {
                    expected: "{ok, V} or {error, E}",
                    actual: "non-2-tuple",
                };
                let (path, observed) = dec.take_err_summary(root, &err);
                return RawOutcome::Mismatch(path, observed, err);
            }
            let tag = read.tuple_element_1based(root, 1).unwrap();
            let payload = read.tuple_element_1based(root, 2).unwrap();
            match tag.as_atom() {
                Some(ATOM_OK) => match T::decode_beam(&dec, payload) {
                    Ok(val) => RawOutcome::Ok(val),
                    Err(error) => {
                        // The retained failure term is the whole reply envelope,
                        // so record the payload's envelope element before taking
                        // the summary to keep the stored path envelope-relative.
                        let error = dec.record_index_err(1, payload, error);
                        let (path, observed) = dec.take_err_summary(payload, &error);
                        RawOutcome::Mismatch(path, observed, error)
                    }
                },
                Some(ATOM_ERROR) => match E::decode_beam(&dec, payload) {
                    Ok(domain_err) => RawOutcome::Domain(domain_err),
                    Err(error) => {
                        let error = dec.record_index_err(1, payload, error);
                        let (path, observed) = dec.take_err_summary(payload, &error);
                        RawOutcome::Mismatch(path, observed, error)
                    }
                },
                _ => {
                    let err = CoreDecodeError::WrongType {
                        expected: "{ok, V} or {error, E}",
                        actual: "2-tuple with unknown tag",
                    };
                    let err = dec.record_index_err(0, tag, err);
                    let (path, observed) = dec.take_err_summary(tag, &err);
                    RawOutcome::Mismatch(path, observed, err)
                }
            }
        })
    };
    match outcome {
        RawOutcome::Ok(val) => Ok(val),
        RawOutcome::Domain(domain_err) => Err(ImportError::Domain(domain_err)),
        RawOutcome::Mismatch(path, observed, error) => {
            Err(ImportError::ResultDecode(DecodeFailure {
                raw_term: reply.into_owned_term(),
                path,
                observed,
                error,
            }))
        }
    }
}

/// Decoding policy for a typed `#[import]` return value.
///
/// `Result<T, E>` decodes `{ok, T}` as the success value and `{error, E}` as
/// [`ImportError::Domain`]. Other types decode the returned term directly.
/// Deriving `Decode` provides that direct policy for owned types. A manual
/// decoder can implement this trait or use `#[import(bare)]`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no BEAM import result policy",
    note = "derive `Decode`, implement `ImportResultPolicy`, or use `#[import(bare)]` to decode the returned term directly"
)]
pub trait ImportResultPolicy {
    /// Value returned by a successful import.
    type Value;
    /// Domain error returned by the BEAM function, if any.
    type Error;

    /// Decodes the returned BEAM term using this policy.
    ///
    /// # Errors
    /// Returns [`ImportError`] if decoding fails or the function returned a domain error.
    fn decode_reply(reply: ImportReply) -> Result<Self::Value, ImportError<Self::Error>>;
}

impl<T, E> ImportResultPolicy for Result<T, E>
where
    T: for<'a> BeamDecode<'a>,
    E: for<'a> BeamDecode<'a>,
{
    type Value = T;
    type Error = E;

    fn decode_reply(reply: ImportReply) -> Result<T, ImportError<E>> {
        decode_import_result_reply(reply)
    }
}

/// Compact multi-root argument bundle for `#[beam_module]` imports.
///
/// Up to `16` immediate arguments (`Small`, `Atom`, `[]`, `{}`, local `Pid`, local
/// `Port`) travel inline on the stack with **zero heap allocations**. When an
/// import exceeds `16` arguments or encodes compound heap values, binaries, or
/// resource handles, all arguments share a **single** `SPACE_DETACHED`
/// [`DetachedTermSlab`] rather than allocating one slab per argument.
pub struct ImportArgPack {
    vm_id: Option<u64>,
    arity: u32,
    roots: ImportArgRoots,
}

enum ImportArgRoots {
    Inline([RawWord; INLINE_EVAL_ARITY]),
    Slab(DetachedTermSlab),
}

impl std::fmt::Debug for ImportArgPack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportArgPack")
            .field("arity", &self.arity)
            .field(
                "inline_only",
                &matches!(self.roots, ImportArgRoots::Inline(_)),
            )
            .finish()
    }
}

impl Default for ImportArgPack {
    fn default() -> Self {
        Self::empty()
    }
}

impl ImportArgPack {
    /// Construct an empty zero-allocation argument pack (`arity == 0`).
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            vm_id: None,
            arity: 0,
            roots: ImportArgRoots::Inline([RawWord::NIL; INLINE_EVAL_ARITY]),
        }
    }

    /// Number of encoded arguments in this pack.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.arity as usize
    }

    /// Returns `true` when `arity == 0`.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.arity == 0
    }

    /// Borrow the inline immediate argument words when no detached slab was needed.
    #[inline]
    #[must_use]
    pub fn inline_immediates(&self) -> Option<&[RawWord]> {
        match &self.roots {
            ImportArgRoots::Inline(roots) => Some(&roots[..self.len()]),
            ImportArgRoots::Slab(_) => None,
        }
    }

    /// Encode a heterogeneous [`EvalArgs`] tuple into an [`ImportArgPack`],
    /// keeping `<= 16` immediate arguments inline on the stack (`0` heap allocations)
    /// and packing compound or `17..=255` arguments into a single `SPACE_DETACHED` slab.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if any argument fails validation or heap limits.
    pub fn from_cohort<C: EvalArgs>(
        cohort: &C,
        atoms: &AtomTable,
        resources: Option<&SharedColdResourceTable>,
        nodes: Option<&NodeIdentityTable>,
        local_node: &Atom,
        creation: u32,
    ) -> Result<Self, CoreEncodeError> {
        let arity =
            usize::from(u8::try_from(cohort.arity()).map_err(|_| CoreEncodeError::SystemLimit)?);
        let mut builder =
            ImportArgBuilder::new(arity, atoms, resources, nodes, local_node, creation);
        cohort.encode_into_import_builder(&mut builder)?;
        if builder.count != arity {
            return Err(CoreEncodeError::SystemLimit);
        }
        builder.finish_encode()
    }

    /// Checks the originating VM before materializing a prepared import.
    ///
    /// # Errors
    /// Returns [`ImportError::ForeignVm`] if the import came from a different VM.
    #[doc(hidden)]
    pub fn check_vm(&self, vm_id: u64) -> Result<(), ImportError> {
        if self.vm_id == Some(vm_id) {
            Ok(())
        } else {
            Err(ImportError::ForeignVm)
        }
    }

    /// Materialize all argument roots onto `owner` in argument order.
    #[must_use]
    pub fn materialize_onto(&self, owner: &mut RegionOwner) -> Option<Vec<RawWord>> {
        let arity = self.arity as usize;
        if arity == 0 {
            return Some(Vec::new());
        }
        let slab = match &self.roots {
            ImportArgRoots::Inline(roots) => return Some(roots[..arity].to_vec()),
            ImportArgRoots::Slab(slab) => slab,
        };
        let from = owner.young_top;
        let (res, ov) =
            owner.with_heap_mut(|h| crate::core_codec::copy_detached_slab_into_heap(slab, h))?;
        let mut tup_w = res.ok()?;
        if let Some(overflow) = ov {
            owner.absorb_overflow(overflow, from, core::slice::from_mut(&mut tup_w));
        }
        owner.with_turn_read(tup_w, |read, tup_bw| {
            let mut out = Vec::with_capacity(arity);
            for i in 1..=arity {
                out.push(read.tuple_element_1based(tup_bw, i)?.raw());
            }
            Some(out)
        })?
    }
}

// Keep overflow coordinates stable across writes until the encoder returns
// its root. Only then can we absorb overflow and relocate that root.
struct ImportArgSink<'a, 'vm> {
    builder: &'a mut ImportArgBuilder<'vm>,
    mark: Option<(usize, YoungMark)>,
    had_owner: bool,
    overflow: Option<OverflowScratch>,
}

impl ImportArgSink<'_, '_> {
    fn with_heap(
        &mut self,
        write: impl FnOnce(&mut HeapMutSink<'_, '_>) -> Result<RawWord, CoreEncodeError>,
    ) -> Result<RawWord, CoreEncodeError> {
        let builder = &mut *self.builder;
        let owner = builder
            .owner
            .get_or_insert_with(|| RegionOwner::with_capacity(128, 0));
        self.mark
            .get_or_insert_with(|| (owner.young_top, owner.young_mark()));
        let (word, overflow) = owner
            .with_heap_mut(|heap| {
                heap.overflow = self.overflow.take();
                let mut sink = HeapMutSink::new(heap, builder.atoms)
                    .with_local_node(builder.local_node.as_str(), builder.creation);
                if let Some(resources) = builder.resources {
                    sink = sink.with_shared_cold_table(resources);
                }
                if let Some(nodes) = builder.nodes {
                    sink = sink.with_node_table(nodes);
                }
                write(&mut sink)
            })
            .ok_or(CoreEncodeError::SystemLimit)?;
        self.overflow = overflow;
        word
    }

    fn finish(mut self, mut root: RawWord) -> Result<RawWord, CoreEncodeError> {
        if let Some(overflow) = self.overflow.take() {
            let owner = self.builder.owner.as_mut().expect("overflow has an owner");
            let from = self.mark.as_ref().expect("overflow has a mark").0;
            owner.absorb_overflow(overflow, from, core::slice::from_mut(&mut root));
        }
        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
            return Err(CoreEncodeError::SystemLimit);
        }
        self.mark = None;
        Ok(root)
    }
}

impl Drop for ImportArgSink<'_, '_> {
    fn drop(&mut self) {
        if let (Some((_, mark)), Some(owner)) = (self.mark.take(), self.builder.owner.as_mut()) {
            if self.had_owner {
                let rewound = owner.rewind_young(mark);
                debug_assert!(rewound, "import argument encoding never collects");
            } else {
                self.builder.owner = None;
            }
        }
    }
}

macro_rules! import_heap_writes {
    ($(fn $name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $name(&mut self, $($arg: $ty),*) -> Result<RawWord, CoreEncodeError> {
            self.with_heap(|sink| sink.$name($($arg),*))
        })*
    };
}

impl TermSink for ImportArgSink<'_, '_> {
    fn atoms(&self) -> &AtomTable {
        self.builder.atoms
    }

    fn local_node_str(&self) -> &str {
        self.builder.local_node.as_str()
    }

    fn local_creation(&self) -> u32 {
        self.builder.creation
    }

    fn node_table(&self) -> &NodeIdentityTable {
        self.builder
            .nodes
            .unwrap_or_else(|| crate::core_codec::fallback_node_table())
    }

    fn shared_cold_table(&self) -> Option<&SharedColdResourceTable> {
        self.builder.resources
    }

    fn write_i64(&mut self, val: i64) -> Result<RawWord, CoreEncodeError> {
        if let Some(word) = RawWord::try_from_i64(val) {
            Ok(word)
        } else {
            self.with_heap(|sink| sink.write_i64(val))
        }
    }

    fn write_u64(&mut self, val: u64) -> Result<RawWord, CoreEncodeError> {
        self.write_u128(u128::from(val))
    }

    fn write_i128(&mut self, val: i128) -> Result<RawWord, CoreEncodeError> {
        if let Ok(small) = i64::try_from(val) {
            self.write_i64(small)
        } else {
            self.with_heap(|sink| sink.write_i128(val))
        }
    }

    fn write_u128(&mut self, val: u128) -> Result<RawWord, CoreEncodeError> {
        if let Ok(small) = i64::try_from(val) {
            self.write_i64(small)
        } else {
            self.with_heap(|sink| sink.write_u128(val))
        }
    }

    fn write_bigint(&mut self, val: &BigInt) -> Result<RawWord, CoreEncodeError> {
        if let Ok(small) = i64::try_from(val) {
            self.write_i64(small)
        } else {
            self.with_heap(|sink| sink.write_bigint(val))
        }
    }

    fn write_tuple(&mut self, elems: &[RawWord]) -> Result<RawWord, CoreEncodeError> {
        if elems.is_empty() {
            Ok(RawWord::EMPTY_TUPLE)
        } else {
            self.with_heap(|sink| sink.write_tuple(elems))
        }
    }

    fn write_cold_resource(
        &mut self,
        alloc_excl: impl FnOnce(&mut ColdResourceTable) -> ColdHandleId,
        alloc_shared: impl FnOnce(&SharedColdResourceTable) -> ColdRef,
    ) -> Result<RawWord, CoreEncodeError> {
        self.with_heap(|sink| sink.write_cold_resource(alloc_excl, alloc_shared))
    }

    fn write_wire_fun(
        &mut self,
        module: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: i32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        self.with_heap(|sink| {
            sink.write_wire_fun(
                module,
                index,
                arity,
                old_index,
                old_uniq,
                uniq,
                creator_pid,
                free_vars,
            )
        })
    }

    import_heap_writes! {
        fn write_f64(val: f64);
        fn write_binary(bytes: &[u8]);
        fn write_cons(head: RawWord, tail: RawWord);
        fn write_map_pairs(pairs: &[(RawWord, RawWord)]);
        fn write_boxed_words(words: &[RawWord]);
        fn write_detached_slab(slab: &DetachedTermSlab);
        fn write_bitstring(bytes: &[u8], bits_in_last_byte: u8);
        fn write_export_fun(module: u32, function: u32, arity: u8);
        fn write_native_record(module: u32, name: u32, exported: bool, fields: &[u32], vals: &[RawWord]);
    }
}

/// Multi-argument encoder used by `#[beam_module]` wrappers to pack all import
/// arguments into one [`ImportArgPack`].
pub struct ImportArgBuilder<'a> {
    vm_id: Option<u64>,
    atoms: &'a AtomTable,
    resources: Option<&'a SharedColdResourceTable>,
    nodes: Option<&'a NodeIdentityTable>,
    local_node: &'a Atom,
    creation: u32,
    inline: [RawWord; INLINE_EVAL_ARITY],
    count: usize,
    reserve: usize,
    spill: Vec<RawWord>,
    owner: Option<RegionOwner>,
}

impl<'a> ImportArgBuilder<'a> {
    /// Construct a multi-argument builder bound to a VM's tables.
    #[must_use]
    pub fn new(
        arity: usize,
        atoms: &'a AtomTable,
        resources: Option<&'a SharedColdResourceTable>,
        nodes: Option<&'a NodeIdentityTable>,
        local_node: &'a Atom,
        creation: u32,
    ) -> Self {
        Self {
            vm_id: None,
            atoms,
            resources,
            nodes,
            local_node,
            creation,
            inline: [RawWord::NIL; INLINE_EVAL_ARITY],
            count: 0,
            reserve: arity.min(255),
            spill: Vec::new(),
            owner: None,
        }
    }

    /// Binds the resulting argument pack to the originating VM.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_vm_id(mut self, vm_id: Option<u64>) -> Self {
        self.vm_id = vm_id;
        self
    }

    /// Encode one borrowed argument into this pack, returning [`CoreEncodeError`] directly.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if `value` fails validation or heap limits.
    pub fn push_encode<T: BeamEncode>(&mut self, value: &T) -> Result<(), CoreEncodeError> {
        if self.count == 255 {
            return Err(CoreEncodeError::SystemLimit);
        }
        if self.count >= INLINE_EVAL_ARITY {
            let remaining = self.reserve.saturating_sub(self.count).max(1);
            self.spill
                .try_reserve(remaining)
                .map_err(|_| CoreEncodeError::SystemLimit)?;
        }
        let mut sink = ImportArgSink {
            had_owner: self.owner.is_some(),
            builder: self,
            mark: None,
            overflow: None,
        };
        let root = value.encode_beam(&mut sink)?;
        let root = sink.finish(root)?;
        if let Some(slot) = self.inline.get_mut(self.count) {
            *slot = root;
        } else {
            self.spill.push(root);
        }
        self.count += 1;
        Ok(())
    }

    /// Encode one borrowed argument into this pack.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError::Encode`] if `value` fails validation or heap limits.
    pub fn push<T: BeamEncode>(&mut self, value: &T) -> Result<(), ImportError> {
        self.push_encode(value).map_err(ImportError::Encode)
    }

    /// Finish encoding and return the packed [`ImportArgPack`] with [`CoreEncodeError`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if extracting a detached slab fails.
    pub fn finish_encode(self) -> Result<ImportArgPack, CoreEncodeError> {
        let arity = self.count as u32;
        if self.owner.is_none() && self.spill.is_empty() {
            return Ok(ImportArgPack {
                vm_id: self.vm_id,
                arity,
                roots: ImportArgRoots::Inline(self.inline),
            });
        }
        let mut owner = self
            .owner
            .unwrap_or_else(|| RegionOwner::with_capacity(self.count + 1, 0));
        owner.reserve_young(1 + self.count);
        let idx = owner.young_top;
        let inline = &self.inline[..self.count.min(INLINE_EVAL_ARITY)];
        owner.young[idx] = RawWord::tuple_header(self.count);
        let split = idx + 1 + inline.len();
        owner.young[idx + 1..split].copy_from_slice(inline);
        owner.young[split..idx + 1 + self.count].copy_from_slice(&self.spill);
        owner.young_top = idx + 1 + self.count;
        let tup = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_YOUNG,
            idx,
        );
        let slab = crate::core_codec::owner_into_detached_slab(owner, tup)?;
        Ok(ImportArgPack {
            vm_id: self.vm_id,
            arity,
            roots: ImportArgRoots::Slab(slab),
        })
    }

    /// Finish encoding and return the packed [`ImportArgPack`].
    ///
    /// # Errors
    ///
    /// Returns [`ImportError::Encode`] if extracting a detached slab fails.
    pub fn finish(self) -> Result<ImportArgPack, ImportError> {
        self.finish_encode().map_err(ImportError::Encode)
    }
}

/// Prepared same-PID service import retaining encoded arguments without borrowing
/// the caller's callback context or local sources.
pub struct ProcessImport<T, E = core::convert::Infallible> {
    registration: &'static BeamModuleImportDeclaration,
    arguments: ImportArgPack,
    decode: fn(ImportReply) -> Result<T, ImportError<E>>,
}

impl<T, E> std::fmt::Debug for ProcessImport<T, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessImport")
            .field("registration", &self.registration)
            .field("arity", &self.arguments.len())
            .finish()
    }
}

impl<T, E> ProcessImport<T, E> {
    /// Construct a prepared process import from a packed argument bundle.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(
        registration: &'static BeamModuleImportDeclaration,
        arguments: ImportArgPack,
        decode: fn(ImportReply) -> Result<T, ImportError<E>>,
    ) -> Self {
        Self {
            registration,
            arguments,
            decode,
        }
    }

    /// Borrow the target MFA registration.
    #[must_use]
    pub const fn registration(&self) -> &'static BeamModuleImportDeclaration {
        self.registration
    }

    /// Consume into the registration, arguments, and result decoder.
    #[must_use]
    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        &'static BeamModuleImportDeclaration,
        ImportArgPack,
        fn(ImportReply) -> Result<T, ImportError<E>>,
    ) {
        (self.registration, self.arguments, self.decode)
    }
}

/// Encodes import arguments into a VM-bound [`ImportArgPack`].
pub trait ImportArgumentEncoder {
    /// Start packing `arity` arguments using this host's VM atom, resource, and node tables.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] if BEAM imports are unavailable.
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError>;

    /// Encode one `value` into a standalone [`DetachedTermSlab`].
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] if BEAM imports are unavailable or encoding fails.
    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError>;
}

/// Helper for `ImportArgumentEncoder` implementations holding VM tables.
///
/// # Errors
///
/// Returns [`ImportError::Encode`] if `value` fails to encode.
pub fn encode_arg_with_vm_tables<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
) -> Result<DetachedTermSlab, ImportError> {
    encode_to_detached_slab_with_node(value, atoms, resources, nodes, local_node, creation)
        .map_err(ImportError::Encode)
}

/// Blocking isolated-process import host (`Node`).
pub trait BlockingImportHost: ImportArgumentEncoder {
    /// Invoke `registration` on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_blocking(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Async isolated-process import host (`Node`).
pub trait AsyncImportHost: ImportArgumentEncoder + Sync {
    /// Invoke `registration` asynchronously on an isolated BEAM process with `timeout`.
    fn invoke_import_async(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

impl<H: ImportArgumentEncoder + ?Sized> ImportArgumentEncoder for &H {
    #[inline]
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        (**self).begin_import_args(arity)
    }

    #[inline]
    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        (**self).encode_import_arg(value)
    }
}

impl<H: BlockingImportHost + ?Sized> BlockingImportHost for &H {
    #[inline]
    fn invoke_import_blocking(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError> {
        (**self).invoke_import_blocking(registration, args, timeout)
    }
}

impl<H: AsyncImportHost + ?Sized> AsyncImportHost for &H {
    #[inline]
    fn invoke_import_async(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_ {
        (**self).invoke_import_async(registration, args, timeout)
    }
}

/// Cooperative fiber isolated-process import host (`Fiber`).
pub trait FiberImportHost: ImportArgumentEncoder {
    /// Invoke `registration` from a fiber on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_fiber(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Exclusive process context capable of preparing same-PID `#[import(process)]` calls.
pub trait PrepareProcessImportHost: ImportArgumentEncoder {
    /// Verify that this runtime supports BEAM execution before encoding arguments.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError::Unavailable`] when BEAM execution is disabled.
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        Ok(())
    }
}

/// Async same-PID `#[import(process)]` host (`AsyncCtx`).
pub trait AsyncProcessImportHost: PrepareProcessImportHost + Send {
    /// Execute `registration` under the caller's own PID.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

/// Blocking OS-thread same-PID `#[import(process)]` host (`ThreadCtx`).
pub trait BlockingProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the caller's own PID on its OS thread.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError>;
}

/// Cooperative fiber same-PID `#[import(process)]` host (`Fiber`).
pub trait FiberProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the fiber's own PID.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError>;
}

/// Disposes of a caught panic payload without unwinding even when the
/// payload's own `Drop` (or a nested panic payload's `Drop`) panics.
fn dispose_panic_payload(payload: Box<dyn std::any::Any + Send>) {
    if let Err(secondary) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload)))
        && let Err(tertiary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(secondary)))
    {
        std::mem::forget(tertiary);
    }
}

/// Retires one encoded import argument for generated import wrappers.
///
/// A panicking `Drop` is held in `first_panic` instead of unwinding, so the
/// wrapper can retire every argument and then re-raise the first panic with
/// [`finish_import_retirement`].
#[doc(hidden)]
pub fn retire_import_argument<T>(
    value: T,
    first_panic: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _retired = value;
    }));
    if let Err(payload) = retired {
        if first_panic.is_some() {
            // Disposing a discarded outcome stays contained (including nested
            // panicking payload destructors) so the retirement loop keeps
            // running through the whole argument cohort.
            dispose_panic_payload(payload);
        } else {
            *first_panic = Some(payload);
        }
    }
}

/// Re-raises the first panic [`retire_import_argument`] held, if any.
#[doc(hidden)]
pub fn finish_import_retirement(first_panic: Option<Box<dyn std::any::Any + Send>>) {
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_encodes_compound_argument_once_across_overflow() {
        use std::cell::Cell;

        struct Counted<'a>(&'a Cell<usize>);
        impl BeamEncode for Counted<'_> {
            fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                self.0.set(self.0.get() + 1);
                (vec![42_i64; 255], "after overflow").encode_beam(sink)
            }
        }

        let atoms = AtomTable::with_bootstrap();
        let count = Cell::new(0);
        let pack = ImportArgPack::from_cohort(
            &(1_i64, Counted(&count)),
            &atoms,
            None,
            None,
            &Atom::known("nonode@nohost"),
            0,
        )
        .expect("pack arguments");
        assert_eq!(count.get(), 1);
        let mut owner = RegionOwner::with_capacity(8, 0);
        let roots = pack.materialize_onto(&mut owner).expect("import roots");
        assert_eq!(roots[0].as_small(), Some(1));
        let decoded = owner.with_turn_read(roots[1], |read, root| {
            let scratch = TurnByteScratch::new();
            <(Vec<i64>, String)>::decode_beam(&TurnDecoder::new(read, &atoms, &scratch), root)
        });
        assert_eq!(decoded, Some(Ok((vec![42; 255], "after overflow".into()))));
    }

    #[test]
    fn import_packs_mixed_owned_terms_past_the_inline_buffer() {
        let atoms = AtomTable::with_bootstrap();
        let node = Atom::known("nonode@nohost");
        let mut values = vec![OwnedTerm::from_i64(42); 16];
        values.push(OwnedTerm::encode(&(Atom::known("ok"), "tail")).unwrap());
        let pack =
            ImportArgPack::from_cohort(&values.as_slice(), &atoms, None, None, &node, 0).unwrap();
        let mut owner = RegionOwner::with_capacity(8, 0);
        let roots = pack.materialize_onto(&mut owner).unwrap();
        assert_eq!(roots.len(), 17);
        assert_eq!(roots[15].as_small(), Some(42));
        let decoded = owner.with_turn_read(roots[16], |read, root| {
            let scratch = TurnByteScratch::new();
            <(Atom, String)>::decode_beam(&TurnDecoder::new(read, &atoms, &scratch), root)
        });
        assert_eq!(decoded, Some(Ok((Atom::known("ok"), "tail".to_owned()))));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn import_serializes_json_once() {
        use std::cell::Cell;

        struct Counted<'a>(&'a Cell<usize>);
        impl serde::Serialize for Counted<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.0.set(self.0.get() + 1);
                serializer.serialize_str("serialized once")
            }
        }

        let atoms = AtomTable::with_bootstrap();
        let node = Atom::known("nonode@nohost");
        let count = Cell::new(0);
        let mut builder = ImportArgBuilder::new(1, &atoms, None, None, &node, 0);
        builder
            .push_encode(&crate::types::Json(Counted(&count)))
            .unwrap();
        let pack = builder.finish_encode().unwrap();
        assert_eq!(pack.len(), 1);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn eval_checks_dynamic_arity_before_encoding() {
        struct NeverEncode;
        impl BeamEncode for NeverEncode {
            fn encode_beam<S: TermSink>(&self, _: &mut S) -> Result<RawWord, CoreEncodeError> {
                panic!("oversized argument list reached encoder")
            }
        }
        let atoms = AtomTable::with_bootstrap();
        let node = Atom::known("nonode@nohost");
        fn check(args: impl EvalArgs, expected: usize, atoms: &AtomTable, node: &Atom) {
            let pack = ImportArgPack::from_cohort(&args, atoms, None, None, node, 0).unwrap();
            assert_eq!(pack.len(), expected);
            let mut owner = RegionOwner::with_capacity(8, 0);
            assert_eq!(
                pack.materialize_onto(&mut owner),
                Some(vec![RawWord::small(1); expected])
            );
        }
        check((), 0, &atoms, &node);
        check((1_i64,), 1, &atoms, &node);
        check([1_i64; 8], 8, &atoms, &node);
        check(vec![1_i64; 9], 9, &atoms, &node);
        let array = [1_i64; 16];
        let vector = vec![1_i64; 17];
        check(array, 16, &atoms, &node);
        check(&vector, 17, &atoms, &node);
        assert_eq!(array.len(), 16);
        assert_eq!(vector.len(), 17);
        check(&[1_i64; 255][..], 255, &atoms, &node);
        assert!(matches!(
            ImportArgPack::from_cohort(&[const { NeverEncode }; 256], &atoms, None, None, &node, 0),
            Err(CoreEncodeError::SystemLimit)
        ));
    }
}
