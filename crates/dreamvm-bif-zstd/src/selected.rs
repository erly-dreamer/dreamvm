//! Selected process-owned Zstd leaf continuations.
//!
//! Resident arguments remain in the scheduler yielding-root slab until their
//! lexical projection completes. Regular leaves execute one OTP-bounded
//! libzstd operation on the scheduler. OTP's four dirty CPU leaves first copy
//! every byte and project every resource into host-owned state, then transfer
//! that state into the VM's bounded cancellable blocking pool.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, YieldingBifContinuation,
    YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_resources::async_bif::owning_pid_attribution;
use dreamvm_resources::native_trap::{BlockingSubmitError, trap_blocking_resume_future_with};
use dreamvm_resources::{NifResource, Resource};
use dreamvm_term::{
    BuiltTerm, CanonicalMapBuildBudget, OwnedBinaryBytes, Pid, RegionSetNumber,
    RegionSetTermBuildRejection, ResourceRef, TermBuilder,
};
use erly_symbols::Atom;
use num_traits::ToPrimitive as _;

use crate::backend::{
    self, CodecOutcome, CompressCtx, CompressDict, DecompressCtx, DecompressDict, EndDirective,
    FrameHeader, ParamError, ParamGet, ParamValue,
};

const BYTE_SLICE: usize = 64 * 1024;

/// Number of lexical OTP Zstd NIF leaves linked by the selected provider.
#[doc(hidden)]
pub const ZSTD_LEAF_COUNT: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ByteMode {
    ExactBinary,
    Iodata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    InitCompress,
    LoadCompressDictionary,
    RefCompressDictionary,
    SetCompressParameter,
    GetCompressParameter,
    SetPledgedSourceSize,
    CompressStream,
    CompressReset,
    CompressClose,
    InitDecompress,
    LoadDecompressDictionary,
    RefDecompressDictionary,
    SetDecompressParameter,
    GetDecompressParameter,
    DecompressStream,
    DecompressReset,
    DecompressClose,
    CreateCompressDictionary,
    CreateDecompressDictionary,
    CompressDictionaryId,
    DecompressDictionaryId,
    RawDictionaryId,
    FrameDictionaryId,
    FrameHeader,
}

impl Operation {
    const fn arity(self) -> usize {
        match self {
            Self::InitCompress | Self::InitDecompress => 0,
            Self::CompressReset
            | Self::CompressClose
            | Self::DecompressReset
            | Self::DecompressClose
            | Self::CreateDecompressDictionary
            | Self::CompressDictionaryId
            | Self::DecompressDictionaryId
            | Self::RawDictionaryId
            | Self::FrameDictionaryId
            | Self::FrameHeader => 1,
            Self::LoadCompressDictionary
            | Self::RefCompressDictionary
            | Self::GetCompressParameter
            | Self::SetPledgedSourceSize
            | Self::LoadDecompressDictionary
            | Self::RefDecompressDictionary
            | Self::GetDecompressParameter
            | Self::CreateCompressDictionary => 2,
            Self::SetCompressParameter
            | Self::CompressStream
            | Self::SetDecompressParameter
            | Self::DecompressStream => 3,
        }
    }

    const fn byte_input(self) -> Option<(usize, ByteMode)> {
        match self {
            Self::CompressStream | Self::DecompressStream => Some((1, ByteMode::ExactBinary)),
            Self::CreateCompressDictionary | Self::CreateDecompressDictionary => {
                Some((0, ByteMode::ExactBinary))
            }
            Self::LoadCompressDictionary | Self::LoadDecompressDictionary => {
                Some((1, ByteMode::Iodata))
            }
            Self::RawDictionaryId | Self::FrameDictionaryId | Self::FrameHeader => {
                Some((0, ByteMode::Iodata))
            }
            _ => None,
        }
    }

    #[cfg(test)]
    const fn is_dirty(self) -> bool {
        matches!(
            self,
            Self::LoadCompressDictionary
                | Self::LoadDecompressDictionary
                | Self::CreateCompressDictionary
                | Self::CreateDecompressDictionary
        )
    }
}

struct ZstdSeed {
    operation: Operation,
    owner: Option<Pid>,
    precomputed_error: Option<String>,
}

impl ZstdSeed {
    fn start(operation: Operation) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            owner: owning_pid_attribution(),
            precomputed_error: None,
        })
    }

    fn zstd_error(operation: Operation, message: String) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            owner: owning_pid_attribution(),
            precomputed_error: Some(message),
        })
    }
}

impl YieldingBifSeed for ZstdSeed {
    fn root_seed_count(&self) -> usize {
        self.operation.arity()
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.operation.arity()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !snapshots.is_empty() || roots.len() != self.operation.arity() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let collector = if self.precomputed_error.is_none() {
            self.operation.byte_input().map(|(index, mode)| {
                ByteCollector::new(
                    *roots
                        .get(index)
                        .expect("a byte argument belongs to the operation arity"),
                    mode,
                )
            })
        } else {
            None
        };
        Ok(Box::new(ZstdContinuation {
            operation: self.operation,
            owner: self.owner,
            roots: roots.to_vec().into_boxed_slice(),
            collector,
            bytes: None,
            precomputed_error: self.precomputed_error,
        }))
    }
}

#[derive(Clone, Copy)]
enum BytePiece {
    Value(YieldingRootId),
    Binary {
        root: YieldingRootId,
        offset: usize,
        len: usize,
    },
}

struct ByteCollector {
    mode: ByteMode,
    stack: Vec<BytePiece>,
    bytes: Vec<u8>,
    initialized: bool,
}

enum ByteCollection {
    Pending { reductions: u32 },
    Complete(Vec<u8>),
    Invalid,
}

impl ByteCollector {
    fn new(root: YieldingRootId, mode: ByteMode) -> Self {
        Self {
            mode,
            stack: vec![BytePiece::Value(root)],
            bytes: Vec::new(),
            initialized: false,
        }
    }

    fn copy_slice(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
        offset: usize,
        len: usize,
        budget: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        let copy = len.min(*budget);
        self.bytes
            .try_reserve(copy)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let start = self.bytes.len();
        self.bytes.resize(start + copy, 0);
        if !context.copy_binary_window(root, offset, &mut self.bytes[start..])? {
            self.bytes.truncate(start);
            return Err(YieldingResumeFailure::Projection);
        }
        *budget -= copy;
        if copy < len {
            self.stack.push(BytePiece::Binary {
                root,
                offset: offset + copy,
                len: len - copy,
            });
        } else {
            context.release_root(root)?;
        }
        Ok(())
    }

    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<ByteCollection, YieldingResumeFailure> {
        if !self.initialized {
            let BytePiece::Value(root) = self.stack[0] else {
                return Err(YieldingResumeFailure::BackendInvariant);
            };
            if self.mode == ByteMode::ExactBinary {
                let Some(len) = context.binary_len(root)? else {
                    return Ok(ByteCollection::Invalid);
                };
                self.bytes
                    .try_reserve_exact(len)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                self.stack[0] = BytePiece::Binary {
                    root,
                    offset: 0,
                    len,
                };
            }
            self.initialized = true;
        }

        let mut budget = BYTE_SLICE;
        let before = self.bytes.len();
        while budget != 0 {
            let Some(piece) = self.stack.pop() else {
                return Ok(ByteCollection::Complete(std::mem::take(&mut self.bytes)));
            };
            match piece {
                BytePiece::Binary { root, offset, len } => {
                    self.copy_slice(context, root, offset, len, &mut budget)?;
                }
                BytePiece::Value(root) => {
                    if let Some(len) = context.binary_len(root)? {
                        self.stack.push(BytePiece::Binary {
                            root,
                            offset: 0,
                            len,
                        });
                        continue;
                    }
                    if let Some(byte) = context.small_integer(root)? {
                        let Ok(byte) = u8::try_from(byte) else {
                            return Ok(ByteCollection::Invalid);
                        };
                        self.bytes
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.bytes.push(byte);
                        context.release_root(root)?;
                        budget -= 1;
                        continue;
                    }
                    match context.pop_list_root(root)? {
                        YieldingListCell::Cons { head } => {
                            self.stack
                                .try_reserve(2)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.stack.push(BytePiece::Value(root));
                            self.stack.push(BytePiece::Value(head));
                            budget -= 1;
                        }
                        YieldingListCell::Nil => {
                            context.release_root(root)?;
                            budget -= 1;
                        }
                        YieldingListCell::Improper => return Ok(ByteCollection::Invalid),
                    }
                }
            }
        }
        let work = self.bytes.len().saturating_sub(before).max(1);
        Ok(ByteCollection::Pending {
            reductions: u32::try_from(work.div_ceil(16)).unwrap_or(u32::MAX),
        })
    }
}

struct ZstdContinuation {
    operation: Operation,
    owner: Option<Pid>,
    roots: Box<[YieldingRootId]>,
    collector: Option<ByteCollector>,
    bytes: Option<Vec<u8>>,
    precomputed_error: Option<String>,
}

enum ZstdValue {
    Atom(&'static str),
    Unsigned(u64),
    Resource(ResourceRef),
    Codec(CodecOutcome),
    Param(ParamGet),
    InvalidDictionary(&'static str),
    FrameHeader(FrameHeader),
}

fn build_value<'build>(
    builder: &mut TermBuilder<'build>,
    value: ZstdValue,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match value {
        ZstdValue::Atom(name) => builder.atom(Atom::known(name)),
        ZstdValue::Unsigned(value) => builder.unsigned_integer(value),
        ZstdValue::Resource(resource) => builder.resource_magic_reference(resource),
        ZstdValue::Param(ParamGet::Int(value)) => builder.signed_integer(value),
        ZstdValue::Param(ParamGet::Bool(value)) => {
            builder.atom(Atom::known(if value { "true" } else { "false" }))
        }
        ZstdValue::Param(ParamGet::Strategy(value)) => builder.atom(Atom::known(value)),
        ZstdValue::InvalidDictionary(reason) => {
            let error = builder.atom(Atom::known("error"))?;
            let reason = builder.atom(Atom::known(reason))?;
            builder.tuple(&[error, reason])
        }
        ZstdValue::Codec(CodecOutcome::ContinueRem { remainder, output }) => {
            let tag = builder.atom(Atom::known("continue"))?;
            let remainder = builder.binary(OwnedBinaryBytes::from_vec(remainder))?;
            let output = builder.binary(OwnedBinaryBytes::from_vec(output))?;
            builder.tuple(&[tag, remainder, output])
        }
        ZstdValue::Codec(CodecOutcome::Continue { output }) => {
            let tag = builder.atom(Atom::known("continue"))?;
            let output = builder.binary(OwnedBinaryBytes::from_vec(output))?;
            builder.tuple(&[tag, output])
        }
        ZstdValue::Codec(CodecOutcome::Flush { output }) => {
            let tag = builder.atom(Atom::known("flush"))?;
            let output = builder.binary(OwnedBinaryBytes::from_vec(output))?;
            builder.tuple(&[tag, output])
        }
        ZstdValue::Codec(CodecOutcome::Done { output }) => {
            let tag = builder.atom(Atom::known("done"))?;
            let output = builder.binary(OwnedBinaryBytes::from_vec(output))?;
            builder.tuple(&[tag, output])
        }
        ZstdValue::FrameHeader(header) => {
            let content_size = match header.frame_content_size {
                Some(value) => builder.unsigned_integer(value)?,
                None => builder.atom(Atom::known("undefined"))?,
            };
            let window_size = builder.unsigned_integer(header.window_size)?;
            let block_size = builder.unsigned_integer(u64::from(header.block_size_max))?;
            let frame_type = builder.atom(Atom::known(if header.is_skippable {
                "ZSTD_skippableFrame"
            } else {
                "ZSTD_frame"
            }))?;
            let header_size = builder.unsigned_integer(u64::from(header.header_size))?;
            let dict_id = builder.unsigned_integer(u64::from(header.dict_id))?;
            let checksum = builder.atom(Atom::known(if header.checksum_flag {
                "true"
            } else {
                "false"
            }))?;
            let pairs = [
                (builder.atom(Atom::known("frameContentSize"))?, content_size),
                (builder.atom(Atom::known("windowSize"))?, window_size),
                (builder.atom(Atom::known("blockSizeMax"))?, block_size),
                (builder.atom(Atom::known("frameType"))?, frame_type),
                (builder.atom(Atom::known("headerSize"))?, header_size),
                (builder.atom(Atom::known("dictID"))?, dict_id),
                (builder.atom(Atom::known("checksumFlag"))?, checksum),
            ];
            // The seven fixed atom keys charge 82 semantic source units.
            // Canonical ordering admits its conservative comparison bound:
            // (7 * ceil(log2(7)) + 6) * 82^2 + 82 + (7 * 3 + 7).
            // This is a work bound for the fixed schema, not heap capacity.
            let semantic_work = 27 * 82 * 82 + 82 + 28;
            let map = builder.canonical_map(
                &pairs,
                CanonicalMapBuildBudget::new(7, 64, semantic_work, 8_192),
            )?;
            let ok = builder.atom(Atom::known("ok"))?;
            builder.tuple(&[ok, map])
        }
    }
}

fn return_value(
    context: &mut YieldingResumeContext<'_>,
    value: ZstdValue,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.return_term(&[], move |builder, roots| {
        debug_assert!(roots.is_empty());
        let value = build_value(builder, value)?;
        builder.select_result(value)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn raise_atom(
    context: &mut YieldingResumeContext<'_>,
    reason: &'static str,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_error(&[], move |builder, roots| {
        debug_assert!(roots.is_empty());
        let reason = builder.atom(Atom::known(reason))?;
        builder.select_result(reason)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn raise_zstd(
    context: &mut YieldingResumeContext<'_>,
    message: String,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_error(&[], move |builder, roots| {
        debug_assert!(roots.is_empty());
        let tag = builder.atom(Atom::known("zstd_error"))?;
        let message = builder.binary(OwnedBinaryBytes::from_vec(message.into_bytes()))?;
        let reason = builder.tuple(&[tag, message])?;
        builder.select_result(reason)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn raise_param(
    context: &mut YieldingResumeContext<'_>,
    kind: &'static str,
    offender: YieldingRootId,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_error(&[offender], move |builder, roots| {
        let offender = builder.existing(
            roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let kind = builder.atom(Atom::known(kind))?;
        let detail = builder.tuple(&[kind, offender])?;
        let badarg = builder.atom(Atom::known("badarg"))?;
        let reason = builder.tuple(&[badarg, detail])?;
        builder.select_result(reason)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

enum DetachedTerminal {
    Return(ZstdValue),
    ZstdError(String),
    RustPanic,
}

struct ZstdResumeRecipe(DetachedTerminal);

impl ResumeRecipe for ZstdResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.0 {
            DetachedTerminal::Return(value) => context.return_term(move |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = build_value(builder, value)?;
                builder.select_result(value)
            }),
            DetachedTerminal::ZstdError(message) => {
                context.raise_term(Class::Error, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let tag = builder.atom(Atom::known("zstd_error"))?;
                    let message =
                        builder.binary(OwnedBinaryBytes::from_vec(message.into_bytes()))?;
                    let reason = builder.tuple(&[tag, message])?;
                    builder.select_result(reason)
                })
            }
            DetachedTerminal::RustPanic => context.raise_term(Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(Atom::known("rust_panic"))?;
                builder.select_result(reason)
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceAccessFailure {
    Badarg,
    NotOwner,
}

fn resource<T: Send + Sync + 'static>(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Result<Resource<T>, ResourceAccessFailure>, YieldingResumeFailure> {
    let Some(reference) = context.resource_ref(root)? else {
        return Ok(Err(ResourceAccessFailure::Badarg));
    };
    let Ok(resource) = Resource::from_resource_ref(&reference) else {
        return Ok(Err(ResourceAccessFailure::Badarg));
    };
    if resource.is_closed() {
        return Ok(Err(ResourceAccessFailure::Badarg));
    }
    Ok(Ok(resource))
}

/// A backend context that records the process allowed to use it and exposes streaming codec operations.
pub(crate) trait OwnedStreamingContext: NifResource + Send + Sync + 'static {
    type Dict: NifResource + Send + Sync + 'static;
    fn new(owner: Option<Pid>) -> Self;
    fn owner(&self) -> Option<&Pid>;
    fn set_parameter(&mut self, key: &str, value: &ParamValue) -> Result<(), ParamError>;
    fn get_parameter(&self, key: &str) -> Result<ParamGet, ParamError>;
    fn ref_dict(&mut self, dict: &Resource<Self::Dict>) -> Result<(), backend::ZstdError>;
    fn load_dictionary(&mut self, dict: &[u8]) -> Result<(), backend::ZstdError>;
    fn reset(&mut self);
    fn stream(
        &mut self,
        input: &[u8],
        dir: EndDirective,
    ) -> Result<CodecOutcome, backend::ZstdError>;
}

impl OwnedStreamingContext for CompressCtx {
    type Dict = CompressDict;

    fn new(owner: Option<Pid>) -> Self {
        CompressCtx::new(owner)
    }

    fn owner(&self) -> Option<&Pid> {
        CompressCtx::owner(self)
    }

    fn set_parameter(&mut self, key: &str, value: &ParamValue) -> Result<(), ParamError> {
        CompressCtx::set_parameter(self, key, value)
    }

    fn get_parameter(&self, key: &str) -> Result<ParamGet, ParamError> {
        CompressCtx::get_parameter(self, key)
    }

    fn ref_dict(&mut self, dict: &Resource<Self::Dict>) -> Result<(), backend::ZstdError> {
        self.ref_cdict(dict)
    }

    fn load_dictionary(&mut self, dict: &[u8]) -> Result<(), backend::ZstdError> {
        CompressCtx::load_dictionary(self, dict)
    }

    fn reset(&mut self) {
        CompressCtx::reset(self)
    }

    fn stream(
        &mut self,
        input: &[u8],
        dir: EndDirective,
    ) -> Result<CodecOutcome, backend::ZstdError> {
        CompressCtx::stream(self, input, dir)
    }
}

impl OwnedStreamingContext for DecompressCtx {
    type Dict = DecompressDict;

    fn new(owner: Option<Pid>) -> Self {
        DecompressCtx::new(owner)
    }

    fn owner(&self) -> Option<&Pid> {
        DecompressCtx::owner(self)
    }

    fn set_parameter(&mut self, key: &str, value: &ParamValue) -> Result<(), ParamError> {
        DecompressCtx::set_parameter(self, key, value)
    }

    fn get_parameter(&self, key: &str) -> Result<ParamGet, ParamError> {
        DecompressCtx::get_parameter(self, key)
    }

    fn ref_dict(&mut self, dict: &Resource<Self::Dict>) -> Result<(), backend::ZstdError> {
        self.ref_ddict(dict)
    }

    fn load_dictionary(&mut self, dict: &[u8]) -> Result<(), backend::ZstdError> {
        DecompressCtx::load_dictionary(self, dict)
    }

    fn reset(&mut self) {
        DecompressCtx::reset(self)
    }

    fn stream(
        &mut self,
        input: &[u8],
        dir: EndDirective,
    ) -> Result<CodecOutcome, backend::ZstdError> {
        DecompressCtx::stream(self, input, dir)
    }
}

fn guarded_context<C: OwnedStreamingContext>(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    owner: Option<&Pid>,
) -> Result<Result<Resource<C>, ResourceAccessFailure>, YieldingResumeFailure> {
    let resource: Resource<C> = match resource(context, root)? {
        Ok(resource) => resource,
        Err(error) => return Ok(Err(error)),
    };
    let guarded = resource
        .with_value(|value| match (value.owner(), owner) {
            (Some(expected), Some(actual)) if expected != actual => {
                Err(ResourceAccessFailure::NotOwner)
            }
            _ => Ok(()),
        })
        .map_err(|_| ResourceAccessFailure::Badarg)
        .and_then(|result| result);
    Ok(guarded.map(|()| resource))
}

fn access_failure(
    context: &mut YieldingResumeContext<'_>,
    failure: ResourceAccessFailure,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    match failure {
        ResourceAccessFailure::Badarg => {
            context.raise_badarg()?;
            Ok(YieldingBifStep::Complete { reductions: 1 })
        }
        ResourceAccessFailure::NotOwner => raise_atom(context, "not_on_controlling_process"),
    }
}

fn integer_i64(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<i64>, YieldingResumeFailure> {
    Ok(match context.number(root)? {
        Some(RegionSetNumber::Small(value)) => Some(value),
        Some(RegionSetNumber::BigInt(value)) => value.to_i64(),
        Some(RegionSetNumber::Float(_)) | None => None,
    })
}

fn integer_u64(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<u64>, YieldingResumeFailure> {
    Ok(match context.number(root)? {
        Some(RegionSetNumber::Small(value)) => u64::try_from(value).ok(),
        Some(RegionSetNumber::BigInt(value)) => value.to_u64(),
        Some(RegionSetNumber::Float(_)) | None => None,
    })
}

fn param_value(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<ParamValue>, YieldingResumeFailure> {
    if let Some(atom) = context.atom_identity(root)? {
        return Ok(Some(match atom.as_str() {
            "true" => ParamValue::Bool(true),
            "false" => ParamValue::Bool(false),
            value => ParamValue::Atom(value.to_owned()),
        }));
    }
    Ok(integer_i64(context, root)?.map(ParamValue::Int))
}

fn finish_param_error(
    context: &mut YieldingResumeContext<'_>,
    error: ParamError,
    key: YieldingRootId,
    value: YieldingRootId,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    match error {
        ParamError::InvalidKey => raise_param(context, "invalid_key", key),
        ParamError::InvalidValue => raise_param(context, "invalid_value", value),
        ParamError::Zstd(message) => raise_zstd(context, message),
    }
}

fn badarg(
    context: &mut YieldingResumeContext<'_>,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_badarg()?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn atom_name(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Option<String>, YieldingResumeFailure> {
    Ok(context
        .atom_identity(root)?
        .map(|atom| atom.as_str().to_owned()))
}

fn worker_terminal(result: DetachedTerminal) -> Box<dyn ResumeRecipe + Send> {
    Box::new(ZstdResumeRecipe(result))
}

fn dirty_trap<OP>(
    context: &mut YieldingResumeContext<'_>,
    operation: OP,
) -> Result<YieldingBifStep, YieldingResumeFailure>
where
    OP: FnOnce(dreamvm_resources::CancelToken) -> DetachedTerminal + Send + 'static,
{
    match trap_blocking_resume_future_with(operation, worker_terminal, || {
        worker_terminal(DetachedTerminal::RustPanic)
    }) {
        Ok(future) => Ok(YieldingBifStep::Trap {
            future,
            reductions: 1,
        }),
        Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
            raise_atom(context, "system_limit")
        }
    }
}

fn detached_zstd<T>(
    result: Result<T, backend::ZstdError>,
    map: impl FnOnce(T) -> ZstdValue,
) -> DetachedTerminal {
    match result {
        Ok(value) => DetachedTerminal::Return(map(value)),
        Err(error) => DetachedTerminal::ZstdError(error.0),
    }
}

impl ZstdContinuation {
    fn finish_collection(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let Some(collector) = self.collector.as_mut() else {
            return Ok(None);
        };
        match collector.resume(context)? {
            ByteCollection::Pending { reductions } => {
                Ok(Some(YieldingBifStep::Yielded { reductions }))
            }
            ByteCollection::Invalid => Ok(Some(badarg(context)?)),
            ByteCollection::Complete(bytes) => {
                self.bytes = Some(bytes);
                self.collector = None;
                Ok(None)
            }
        }
    }

    fn stream_context<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Result<Resource<C>, ResourceAccessFailure>, YieldingResumeFailure> {
        guarded_context(context, root, self.owner.as_ref())
    }

    fn finish_zstd_result<T>(
        &self,
        context: &mut YieldingResumeContext<'_>,
        result: Result<T, backend::ZstdError>,
        map: impl FnOnce(T) -> ZstdValue,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match result {
            Ok(value) => return_value(context, map(value)),
            Err(error) => raise_zstd(context, error.0),
        }
    }

    fn init_streaming_context<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let resource = Resource::new(C::new(self.owner.clone()));
        return_value(context, ZstdValue::Resource(resource.as_resource_ref()))
    }

    fn run_stream<C: OwnedStreamingContext>(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let resource = match self.stream_context::<C>(context, roots[0])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        let Some(directive) = integer_i64(context, roots[2])?.and_then(EndDirective::from_i64)
        else {
            return badarg(context);
        };
        let bytes = self
            .bytes
            .take()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let result = resource
            .with_value_mut(|ctx| ctx.stream(&bytes, directive))
            .map_err(|_| ResourceAccessFailure::Badarg);
        match result {
            Ok(result) => self.finish_zstd_result(context, result, ZstdValue::Codec),
            Err(error) => access_failure(context, error),
        }
    }

    fn set_param<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let key = atom_name(context, roots[1])?;
        let value = param_value(context, roots[2])?;
        let result = match (key.as_deref(), value.as_ref()) {
            (None, _) => Err(ParamError::InvalidKey),
            (Some(_), None) => Err(ParamError::InvalidValue),
            (Some(key), Some(value)) => {
                let resource = match self.stream_context::<C>(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                match resource.with_value_mut(|ctx| ctx.set_parameter(key, value)) {
                    Ok(result) => result,
                    Err(_) => return badarg(context),
                }
            }
        };
        match result {
            Ok(()) => return_value(context, ZstdValue::Atom("ok")),
            Err(error) => finish_param_error(context, error, roots[1], roots[2]),
        }
    }

    fn get_param<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let Some(key) = atom_name(context, roots[1])? else {
            return raise_param(context, "invalid_key", roots[1]);
        };
        let resource = match self.stream_context::<C>(context, roots[0])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        let result = resource
            .with_value(|ctx| ctx.get_parameter(&key))
            .map_err(|_| ResourceAccessFailure::Badarg);
        match result {
            Ok(Ok(value)) => return_value(context, ZstdValue::Param(value)),
            Ok(Err(error)) => finish_param_error(context, error, roots[1], roots[1]),
            Err(error) => access_failure(context, error),
        }
    }

    fn ref_dictionary<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let ctx = match self.stream_context::<C>(context, roots[0])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        let dict = match resource::<C::Dict>(context, roots[1])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        let result = ctx
            .with_value_mut(|ctx| ctx.ref_dict(&dict))
            .map_err(|_| ResourceAccessFailure::Badarg);
        match result {
            Ok(result) => self.finish_zstd_result(context, result, |_| ZstdValue::Atom("ok")),
            Err(error) => access_failure(context, error),
        }
    }

    fn reset_or_close<C: OwnedStreamingContext>(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reset: bool,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let resource = match self.stream_context::<C>(context, roots[0])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        if reset {
            resource
                .with_value_mut(C::reset)
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        } else {
            resource.close();
        }
        return_value(context, ZstdValue::Atom("ok"))
    }

    fn load_dictionary<C: OwnedStreamingContext>(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        let resource = match self.stream_context::<C>(context, roots[0])? {
            Ok(resource) => resource,
            Err(error) => return access_failure(context, error),
        };
        let bytes = self
            .bytes
            .take()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        dirty_trap(context, move |cancel| {
            if cancel.is_cancelled() {
                return DetachedTerminal::RustPanic;
            }
            let result = resource
                .with_value_mut(|ctx| ctx.load_dictionary(&bytes))
                .map_err(|_| backend::ZstdError("context resource is closed".to_owned()))
                .and_then(|result| result);
            detached_zstd(result, |_| ZstdValue::Atom("ok"))
        })
    }

    fn run(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        match self.operation {
            Operation::InitCompress => self.init_streaming_context::<CompressCtx>(context),
            Operation::InitDecompress => self.init_streaming_context::<DecompressCtx>(context),
            Operation::CompressStream => self.run_stream::<CompressCtx>(context),
            Operation::DecompressStream => self.run_stream::<DecompressCtx>(context),
            Operation::SetPledgedSourceSize => {
                let resource = match self.stream_context::<CompressCtx>(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let Some(size) = integer_u64(context, roots[1])? else {
                    return badarg(context);
                };
                let result = resource
                    .with_value_mut(|ctx| ctx.set_pledged_src_size(size))
                    .map_err(|_| ResourceAccessFailure::Badarg);
                match result {
                    Ok(result) => {
                        self.finish_zstd_result(context, result, |_| ZstdValue::Atom("ok"))
                    }
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::SetCompressParameter => self.set_param::<CompressCtx>(context),
            Operation::SetDecompressParameter => self.set_param::<DecompressCtx>(context),
            Operation::GetCompressParameter => self.get_param::<CompressCtx>(context),
            Operation::GetDecompressParameter => self.get_param::<DecompressCtx>(context),
            Operation::RefCompressDictionary => self.ref_dictionary::<CompressCtx>(context),
            Operation::RefDecompressDictionary => self.ref_dictionary::<DecompressCtx>(context),
            Operation::CompressReset => self.reset_or_close::<CompressCtx>(context, true),
            Operation::CompressClose => self.reset_or_close::<CompressCtx>(context, false),
            Operation::DecompressReset => self.reset_or_close::<DecompressCtx>(context, true),
            Operation::DecompressClose => self.reset_or_close::<DecompressCtx>(context, false),
            Operation::CompressDictionaryId => {
                let resource = match resource::<CompressDict>(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                match resource.with_value(backend::cdict_id) {
                    Ok(value) => return_value(context, ZstdValue::Unsigned(u64::from(value))),
                    Err(_) => badarg(context),
                }
            }
            Operation::DecompressDictionaryId => {
                let resource = match resource::<DecompressDict>(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                match resource.with_value(backend::ddict_id) {
                    Ok(value) => return_value(context, ZstdValue::Unsigned(u64::from(value))),
                    Err(_) => badarg(context),
                }
            }
            Operation::RawDictionaryId => return_value(
                context,
                ZstdValue::Unsigned(u64::from(backend::dict_id_from_dict(
                    self.bytes
                        .as_deref()
                        .ok_or(YieldingResumeFailure::BackendInvariant)?,
                ))),
            ),
            Operation::FrameDictionaryId => return_value(
                context,
                ZstdValue::Unsigned(u64::from(backend::dict_id_from_frame(
                    self.bytes
                        .as_deref()
                        .ok_or(YieldingResumeFailure::BackendInvariant)?,
                ))),
            ),
            Operation::FrameHeader => match backend::get_frame_header(
                self.bytes
                    .as_deref()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?,
            ) {
                Ok(header) => return_value(context, ZstdValue::FrameHeader(header)),
                Err(error) => raise_zstd(context, error),
            },
            Operation::LoadCompressDictionary => self.load_dictionary::<CompressCtx>(context),
            Operation::LoadDecompressDictionary => self.load_dictionary::<DecompressCtx>(context),
            Operation::CreateCompressDictionary => {
                let Some(level) =
                    integer_i64(context, roots[1])?.and_then(|value| i32::try_from(value).ok())
                else {
                    return badarg(context);
                };
                let bytes = self
                    .bytes
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                dirty_trap(context, move |cancel| {
                    if cancel.is_cancelled() {
                        return DetachedTerminal::RustPanic;
                    }
                    match backend::create_cdict(&bytes, level) {
                        Some(dict) => DetachedTerminal::Return(ZstdValue::Resource(
                            Resource::new(dict).as_resource_ref(),
                        )),
                        None => DetachedTerminal::Return(ZstdValue::InvalidDictionary(
                            "invalid_compress_dict",
                        )),
                    }
                })
            }
            Operation::CreateDecompressDictionary => {
                let bytes = self
                    .bytes
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                dirty_trap(context, move |cancel| {
                    if cancel.is_cancelled() {
                        return DetachedTerminal::RustPanic;
                    }
                    match backend::create_ddict(&bytes) {
                        Some(dict) => DetachedTerminal::Return(ZstdValue::Resource(
                            Resource::new(dict).as_resource_ref(),
                        )),
                        None => DetachedTerminal::Return(ZstdValue::InvalidDictionary(
                            "invalid_decompress_dict",
                        )),
                    }
                })
            }
        }
    }
}

impl YieldingBifContinuation for ZstdContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(message) = self.precomputed_error.take() {
            return raise_zstd(context, message);
        }
        if let Some(step) = self.finish_collection(context)? {
            return Ok(step);
        }
        self.run(context)
    }
}

struct ZstdCodecYoungWriter {
    outcome: Option<CodecOutcome>,
    extra_reductions: u32,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for ZstdCodecYoungWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        let bin_cost = |len: usize| -> (usize, usize) {
            if len <= 64 {
                (3 + len.div_ceil(8), 0)
            } else {
                (6, 1)
            }
        };
        match self.outcome.as_ref() {
            Some(CodecOutcome::ContinueRem { remainder, output }) => {
                let (w1, c1) = bin_cost(remainder.len());
                let (w2, c2) = bin_cost(output.len());
                (w1 + w2 + 4, c1 + c2)
            }
            Some(
                CodecOutcome::Continue { output }
                | CodecOutcome::Flush { output }
                | CodecOutcome::Done { output },
            ) => {
                let (w, c) = bin_cost(output.len());
                (w + 3, c)
            }
            None => (0, 0),
        }
    }

    fn write(
        &mut self,
        ctx: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_bif_traits::NativeYoungCursorOutcome;
        use dreamvm_term::ExecutionWord;

        let Some(outcome) = self.outcome.as_ref() else {
            return Ok(NativeYoungCursorOutcome::Fallback);
        };
        let alloc_bin = |cursor: &mut dreamvm_term::YoungCursor<'_>,
                         bytes: &[u8]|
         -> Result<ExecutionWord, dreamvm_term::YoungAllocError> {
            cursor.alloc_heap_binary(bytes)
        };
        let word = match outcome {
            CodecOutcome::ContinueRem { remainder, output } => {
                let tag = ctx.atom("continue")?;
                let rem = alloc_bin(ctx.cursor, remainder)?;
                let out = alloc_bin(ctx.cursor, output)?;
                ctx.cursor.alloc_tuple_from_slice(&[tag, rem, out])?
            }
            CodecOutcome::Continue { output } => {
                let tag = ctx.atom("continue")?;
                let out = alloc_bin(ctx.cursor, output)?;
                ctx.cursor.alloc_tuple_from_slice(&[tag, out])?
            }
            CodecOutcome::Flush { output } => {
                let tag = ctx.atom("flush")?;
                let out = alloc_bin(ctx.cursor, output)?;
                ctx.cursor.alloc_tuple_from_slice(&[tag, out])?
            }
            CodecOutcome::Done { output } => {
                let tag = ctx.atom("done")?;
                let out = alloc_bin(ctx.cursor, output)?;
                ctx.cursor.alloc_tuple_from_slice(&[tag, out])?
            }
        };
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: self.extra_reductions,
        })
    }

    fn into_fallback(mut self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        let Some(outcome) = self.outcome.take() else {
            return dreamvm_bif_traits::NativeYoungCursorFallback::Exception(
                dreamvm_bif_traits::ExceptionSpec::SystemLimit,
            );
        };
        match dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let val = build_value(builder, ZstdValue::Codec(outcome))?;
            builder.select_result(val)
        }) {
            Ok(plan) => dreamvm_bif_traits::NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => dreamvm_bif_traits::NativeYoungCursorFallback::Exception(
                dreamvm_bif_traits::ExceptionSpec::SystemLimit,
            ),
            Err(_) => dreamvm_bif_traits::NativeYoungCursorFallback::Exception(
                dreamvm_bif_traits::ExceptionSpec::RustPanic,
            ),
        }
    }
}

fn try_fast_stream<'call, C: OwnedStreamingContext>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    operation: Operation,
) -> Option<NativeOutcome<'call>> {
    use dreamvm_term::LexicalTermClass;

    if !call.supports_young_cursor() {
        return None;
    }
    let reference = args
        .with_term_ref(0, |v| v.retain_resource())
        .ok()?
        .ok()??;
    let resource = Resource::<C>::from_resource_ref(&reference).ok()?;
    if resource.is_closed() {
        return None;
    }
    let caller = owning_pid_attribution();
    let owner_ok = resource
        .with_value(|ctx| {
            !matches!((ctx.owner(), caller.as_ref()), (Some(expected), Some(actual)) if expected != actual)
        })
        .ok()?;
    if !owner_ok {
        return None;
    }
    let directive = args.with_term_ref(2, |v| v.as_small()).ok()??;
    let directive = EndDirective::from_i64(directive)?;

    const FAST_STREAM_MAX_BYTES: usize = 256 * 1024;
    let rem_budget = call.reductions_remaining();
    let max_bytes = FAST_STREAM_MAX_BYTES.min(
        (rem_budget as usize)
            .saturating_add(1)
            .saturating_mul(16_384),
    );
    let mut input_len = 0usize;
    let streamed = args
        .with_term_ref(1, |value| {
            if !matches!(value.class()?, LexicalTermClass::Binary { .. }) {
                return Ok(None);
            }
            value.with_binary_bytes(|bytes| {
                if bytes.len() > max_bytes {
                    return None;
                }
                input_len = bytes.len();
                Some(resource.with_value_mut(|ctx| ctx.stream(bytes, directive)))
            })
        })
        .ok()?
        .ok()?;
    let result = streamed??.ok()?;
    let extra_reductions = u32::try_from(input_len / 16_384)
        .unwrap_or(u32::MAX)
        .min(rem_budget);

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            return Some(NativeOutcome::YieldingBifStart(ZstdSeed::zstd_error(
                operation, error.0,
            )));
        }
    };
    if extra_reductions > 0 {
        call.charge_extra_reductions(extra_reductions);
    }
    let mut outcome_opt = Some(outcome);
    if let Ok(Some(native_outcome)) = call.try_return_young_cursor(args, || {
        Box::new(ZstdCodecYoungWriter {
            outcome: outcome_opt.take(),
            extra_reductions: 0,
        })
    }) {
        return Some(native_outcome);
    }
    let Some(outcome) = outcome_opt else {
        // Streaming has already advanced the resource. A backend refusal must
        // become a terminal, never replay the operation on the same input.
        return Some(
            call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                .expect("a refused cursor leaves the exception terminal vacant"),
        );
    };
    let built = call.return_built(args, &[], move |builder| {
        let term = match outcome {
            CodecOutcome::ContinueRem { remainder, output } => {
                let tag = builder.atom(erly_symbols::Atom::known("continue"))?;
                let rem = builder.binary(remainder)?;
                let out = builder.binary(output)?;
                builder.tuple(&[tag, rem, out])?
            }
            CodecOutcome::Continue { output } => {
                let tag = builder.atom(erly_symbols::Atom::known("continue"))?;
                let out = builder.binary(output)?;
                builder.tuple(&[tag, out])?
            }
            CodecOutcome::Flush { output } => {
                let tag = builder.atom(erly_symbols::Atom::known("flush"))?;
                let out = builder.binary(output)?;
                builder.tuple(&[tag, out])?
            }
            CodecOutcome::Done { output } => {
                let tag = builder.atom(erly_symbols::Atom::known("done"))?;
                let out = builder.binary(output)?;
                builder.tuple(&[tag, out])?
            }
        };
        builder.select(term)
    });
    Some(built.unwrap_or_else(|_| {
        call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
            .expect("a refused build leaves the exception terminal vacant")
    }))
}

#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "init_compress_nif",
    arity = 0,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn init_compress_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::InitCompress))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "load_compress_dictionary_nif",
    arity = 2,
    cost = 60,
    charge_owner = "continuation"
)]
pub fn load_compress_dictionary_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::LoadCompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "ref_compress_dictionary_nif",
    arity = 2,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn ref_compress_dictionary_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::RefCompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "set_compress_parameter_nif",
    arity = 3,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn set_compress_parameter_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::SetCompressParameter))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "get_compress_parameter_nif",
    arity = 2,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn get_compress_parameter_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::GetCompressParameter))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "set_pledged_src_size_nif",
    arity = 2,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn set_pledged_src_size_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::SetPledgedSourceSize))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "compress_stream_nif",
    arity = 3,
    cost = 100,
    charge_owner = "continuation"
)]
pub fn compress_stream_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_stream::<CompressCtx>(call, args, Operation::CompressStream) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CompressStream))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "compress_reset_nif",
    arity = 1,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn compress_reset_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CompressReset))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "compress_close_nif",
    arity = 1,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn compress_close_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CompressClose))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "init_decompress_nif",
    arity = 0,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn init_decompress_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::InitDecompress))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "load_decompress_dictionary_nif",
    arity = 2,
    cost = 60,
    charge_owner = "continuation"
)]
pub fn load_decompress_dictionary_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::LoadDecompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "ref_decompress_dictionary_nif",
    arity = 2,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn ref_decompress_dictionary_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::RefDecompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "set_decompress_parameter_nif",
    arity = 3,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn set_decompress_parameter_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::SetDecompressParameter))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "get_decompress_parameter_nif",
    arity = 2,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn get_decompress_parameter_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::GetDecompressParameter))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "decompress_stream_nif",
    arity = 3,
    cost = 100,
    charge_owner = "continuation"
)]
pub fn decompress_stream_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_stream::<DecompressCtx>(call, args, Operation::DecompressStream)
    {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::DecompressStream))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "decompress_reset_nif",
    arity = 1,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn decompress_reset_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::DecompressReset))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "decompress_close_nif",
    arity = 1,
    cost = 20,
    charge_owner = "continuation"
)]
pub fn decompress_close_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::DecompressClose))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "create_cdict_nif",
    arity = 2,
    cost = 100,
    charge_owner = "continuation"
)]
pub fn create_cdict_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CreateCompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "create_ddict_nif",
    arity = 1,
    cost = 100,
    charge_owner = "continuation"
)]
pub fn create_ddict_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CreateDecompressDictionary))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "getDictId_fromCDict_nif",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn get_dict_id_from_cdict_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::CompressDictionaryId))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "getDictId_fromDDict_nif",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn get_dict_id_from_ddict_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::DecompressDictionaryId))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "getDictId_fromDict_nif",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn get_dict_id_from_dict_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::RawDictionaryId))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "getDictId_fromFrame_nif",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn get_dict_id_from_frame_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::FrameDictionaryId))
}
#[dreamvm_bif_macro::bif(
    module = "zstd",
    name = "get_frame_header_nif",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn get_frame_header_nif_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(ZstdSeed::start(Operation::FrameHeader))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPERATIONS: [Operation; 24] = [
        Operation::InitCompress,
        Operation::LoadCompressDictionary,
        Operation::RefCompressDictionary,
        Operation::SetCompressParameter,
        Operation::GetCompressParameter,
        Operation::SetPledgedSourceSize,
        Operation::CompressStream,
        Operation::CompressReset,
        Operation::CompressClose,
        Operation::InitDecompress,
        Operation::LoadDecompressDictionary,
        Operation::RefDecompressDictionary,
        Operation::SetDecompressParameter,
        Operation::GetDecompressParameter,
        Operation::DecompressStream,
        Operation::DecompressReset,
        Operation::DecompressClose,
        Operation::CreateCompressDictionary,
        Operation::CreateDecompressDictionary,
        Operation::CompressDictionaryId,
        Operation::DecompressDictionaryId,
        Operation::RawDictionaryId,
        Operation::FrameDictionaryId,
        Operation::FrameHeader,
    ];

    #[test]
    fn otp_leaf_inventory_marks_exact_dirty_cpu_operations() {
        let dirty: Vec<_> = OPERATIONS
            .into_iter()
            .filter(|operation| operation.is_dirty())
            .collect();
        assert_eq!(
            dirty,
            [
                Operation::LoadCompressDictionary,
                Operation::LoadDecompressDictionary,
                Operation::CreateCompressDictionary,
                Operation::CreateDecompressDictionary,
            ]
        );
    }

    #[test]
    fn dirty_worker_state_is_send_safe_and_semantic() {
        fn assert_send<T: Send>() {}
        assert_send::<Resource<CompressCtx>>();
        assert_send::<Resource<DecompressCtx>>();
        assert_send::<Vec<u8>>();
        assert_send::<DetachedTerminal>();
        assert_send::<ZstdResumeRecipe>();
    }

    #[test]
    fn selected_resources_preserve_type_owner_close_and_drop_lifecycle() {
        use std::sync::atomic::Ordering;

        use dreamvm_resources::NifResource;
        use erly_symbols::Atom;

        let owner = Pid::external(erly_symbols::Pid::new(
            Atom::known("zstd-owner@test"),
            1,
            0,
            0,
        ));
        let before = CompressCtx::live_count().load(Ordering::Relaxed);
        let resource = Resource::new(CompressCtx::new(Some(owner.clone())));
        assert_eq!(
            CompressCtx::live_count().load(Ordering::Relaxed),
            before + 1
        );
        assert_eq!(
            resource.with_value(|context| context.owner().cloned()),
            Ok(Some(owner))
        );

        let reference = resource.as_resource_ref();
        let projected = Resource::<CompressCtx>::from_resource_ref(&reference)
            .expect("the exact selected resource type remains recoverable");
        assert!(Resource::<DecompressCtx>::from_resource_ref(&reference).is_err());
        projected.close();
        assert!(reference.is_closed());
        assert!(resource.with_value(|_| ()).is_err());

        drop(projected);
        drop(resource);
        drop(reference);
        assert_eq!(CompressCtx::live_count().load(Ordering::Relaxed), before);
    }
}

#[cfg(test)]
mod young_cursor_tests {
    use super::*;
    use dreamvm_bif_traits::{
        NativeYoungCursorContext, NativeYoungCursorFallback, NativeYoungCursorWriter,
    };
    use dreamvm_term::{
        RegionSetOwner, RegionSetSegmentState, VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    #[test]
    fn young_cursor_stream_outcome_survives_late_tuple_space_refusal() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let expected = [vec![19; 64], vec![23; 65]];
        let mut writer = Box::new(ZstdCodecYoungWriter {
            outcome: Some(CodecOutcome::ContinueRem {
                remainder: expected[0].clone(),
                output: expected[1].clone(),
            }),
            extra_reductions: 0,
        });
        let mut owner = RegionSetOwner::new_with_capacity(&lease, 512, 64).unwrap();
        let nil = owner.nil_word();
        let empty_tuple = owner.empty_tuple_word();
        {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let mut available = 0;
            while cursor.alloc_cons(nil, nil).is_ok() {
                available += 2;
            }
            drop(cursor);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let leave = writer.capacity_hint().0 - 2;
            for _ in 0..(available - leave).div_ceil(2) {
                cursor.alloc_cons(nil, nil).unwrap();
            }
            let mut intern = |name: &str| Ok(dreamvm_term::atom_registry::intern(name));
            assert!(matches!(
                writer.write(&mut NativeYoungCursorContext {
                    cursor: &mut cursor,
                    args: &[],
                    nil,
                    empty_tuple,
                    intern_atom: &mut intern,
                }),
                Err(dreamvm_term::YoungAllocError::OutOfSpace { .. })
            ));
        }
        let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
            panic!("the completed stream result remains available after rollback");
        };
        let prepared = plan
            .prepare_same_vm_process_term_build(
                |atom| {
                    Ok::<_, core::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                        &atom,
                    ))
                },
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
            )
            .unwrap();
        let result = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                prepared,
            )
            .unwrap()
            .exported_root;
        for (index, bytes) in expected.iter().enumerate() {
            let mut binary = nil;
            assert!(
                owner
                    .project_owner_tuple_element_into(result, index + 1, &mut binary)
                    .unwrap()
            );
            owner
                .with_term_ref(&lease, binary, |value| {
                    value
                        .with_binary_bytes(|actual| assert_eq!(actual, bytes))
                        .unwrap()
                        .unwrap()
                })
                .unwrap();
        }
    }
}
