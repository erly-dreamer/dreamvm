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
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif::owning_pid_attribution;
use dreamvm_resources::native_trap::{BlockingSubmitError, trap_blocking_resume_future_with};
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
}

impl ZstdSeed {
    fn start(operation: Operation) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            owner: owning_pid_attribution(),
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
        let collector = self.operation.byte_input().map(|(index, mode)| {
            ByteCollector::new(
                *roots
                    .get(index)
                    .expect("a byte argument belongs to the operation arity"),
                mode,
            )
        });
        Ok(Box::new(ZstdContinuation {
            operation: self.operation,
            owner: self.owner,
            roots: roots.to_vec().into_boxed_slice(),
            collector,
            bytes: None,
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
            .try_reserve_exact(copy)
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
        ZstdValue::Resource(resource) => builder.resource(resource),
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

fn compress_context(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    owner: Option<&Pid>,
) -> Result<Result<Resource<CompressCtx>, ResourceAccessFailure>, YieldingResumeFailure> {
    let resource: Resource<CompressCtx> = match resource(context, root)? {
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

fn decompress_context(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    owner: Option<&Pid>,
) -> Result<Result<Resource<DecompressCtx>, ResourceAccessFailure>, YieldingResumeFailure> {
    let resource: Resource<DecompressCtx> = match resource(context, root)? {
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

    fn compress(
        &self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Result<Resource<CompressCtx>, ResourceAccessFailure>, YieldingResumeFailure> {
        compress_context(context, root, self.owner.as_ref())
    }

    fn decompress(
        &self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Result<Resource<DecompressCtx>, ResourceAccessFailure>, YieldingResumeFailure> {
        decompress_context(context, root, self.owner.as_ref())
    }

    fn finish_compress_result<T>(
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

    fn run(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let roots = &self.roots;
        match self.operation {
            Operation::InitCompress => {
                let resource = Resource::new(CompressCtx::new(self.owner.clone()));
                return_value(context, ZstdValue::Resource(resource.as_resource_ref()))
            }
            Operation::InitDecompress => {
                let resource = Resource::new(DecompressCtx::new(self.owner.clone()));
                return_value(context, ZstdValue::Resource(resource.as_resource_ref()))
            }
            Operation::CompressStream => {
                let resource = match self.compress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let Some(directive) =
                    integer_i64(context, roots[2])?.and_then(EndDirective::from_i64)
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
                    Ok(result) => self.finish_compress_result(context, result, ZstdValue::Codec),
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::DecompressStream => {
                let resource = match self.decompress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let Some(directive) =
                    integer_i64(context, roots[2])?.and_then(EndDirective::from_i64)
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
                    Ok(result) => self.finish_compress_result(context, result, ZstdValue::Codec),
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::SetPledgedSourceSize => {
                let resource = match self.compress(context, roots[0])? {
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
                        self.finish_compress_result(context, result, |_| ZstdValue::Atom("ok"))
                    }
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::SetCompressParameter | Operation::SetDecompressParameter => {
                let key = atom_name(context, roots[1])?;
                let value = param_value(context, roots[2])?;
                let result = match (key.as_deref(), value.as_ref()) {
                    (None, _) => Err(ParamError::InvalidKey),
                    (Some(_), None) => Err(ParamError::InvalidValue),
                    (Some(key), Some(value)) => match self.operation {
                        Operation::SetCompressParameter => {
                            let resource = match self.compress(context, roots[0])? {
                                Ok(resource) => resource,
                                Err(error) => return access_failure(context, error),
                            };
                            match resource.with_value_mut(|ctx| ctx.set_parameter(key, value)) {
                                Ok(result) => result,
                                Err(_) => return badarg(context),
                            }
                        }
                        Operation::SetDecompressParameter => {
                            let resource = match self.decompress(context, roots[0])? {
                                Ok(resource) => resource,
                                Err(error) => return access_failure(context, error),
                            };
                            match resource.with_value_mut(|ctx| ctx.set_parameter(key, value)) {
                                Ok(result) => result,
                                Err(_) => return badarg(context),
                            }
                        }
                        _ => unreachable!(),
                    },
                };
                match result {
                    Ok(()) => return_value(context, ZstdValue::Atom("ok")),
                    Err(error) => finish_param_error(context, error, roots[1], roots[2]),
                }
            }
            Operation::GetCompressParameter | Operation::GetDecompressParameter => {
                let Some(key) = atom_name(context, roots[1])? else {
                    return raise_param(context, "invalid_key", roots[1]);
                };
                let result = match self.operation {
                    Operation::GetCompressParameter => {
                        let resource = match self.compress(context, roots[0])? {
                            Ok(resource) => resource,
                            Err(error) => return access_failure(context, error),
                        };
                        resource
                            .with_value(|ctx| ctx.get_parameter(&key))
                            .map_err(|_| ResourceAccessFailure::Badarg)
                    }
                    Operation::GetDecompressParameter => {
                        let resource = match self.decompress(context, roots[0])? {
                            Ok(resource) => resource,
                            Err(error) => return access_failure(context, error),
                        };
                        resource
                            .with_value(|ctx| ctx.get_parameter(&key))
                            .map_err(|_| ResourceAccessFailure::Badarg)
                    }
                    _ => unreachable!(),
                };
                match result {
                    Ok(Ok(value)) => return_value(context, ZstdValue::Param(value)),
                    Ok(Err(error)) => finish_param_error(context, error, roots[1], roots[1]),
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::RefCompressDictionary => {
                let ctx = match self.compress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let dict = match resource::<CompressDict>(context, roots[1])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let result = ctx
                    .with_value_mut(|ctx| ctx.ref_cdict(&dict))
                    .map_err(|_| ResourceAccessFailure::Badarg);
                match result {
                    Ok(result) => {
                        self.finish_compress_result(context, result, |_| ZstdValue::Atom("ok"))
                    }
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::RefDecompressDictionary => {
                let ctx = match self.decompress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let dict = match resource::<DecompressDict>(context, roots[1])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                let result = ctx
                    .with_value_mut(|ctx| ctx.ref_ddict(&dict))
                    .map_err(|_| ResourceAccessFailure::Badarg);
                match result {
                    Ok(result) => {
                        self.finish_compress_result(context, result, |_| ZstdValue::Atom("ok"))
                    }
                    Err(error) => access_failure(context, error),
                }
            }
            Operation::CompressReset | Operation::CompressClose => {
                let resource = match self.compress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                if self.operation == Operation::CompressReset {
                    resource
                        .with_value_mut(CompressCtx::reset)
                        .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                } else {
                    resource.close();
                }
                return_value(context, ZstdValue::Atom("ok"))
            }
            Operation::DecompressReset | Operation::DecompressClose => {
                let resource = match self.decompress(context, roots[0])? {
                    Ok(resource) => resource,
                    Err(error) => return access_failure(context, error),
                };
                if self.operation == Operation::DecompressReset {
                    resource
                        .with_value_mut(DecompressCtx::reset)
                        .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                } else {
                    resource.close();
                }
                return_value(context, ZstdValue::Atom("ok"))
            }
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
            Operation::LoadCompressDictionary => {
                let resource = match self.compress(context, roots[0])? {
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
            Operation::LoadDecompressDictionary => {
                let resource = match self.decompress(context, roots[0])? {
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
        if let Some(step) = self.finish_collection(context)? {
            return Ok(step);
        }
        self.run(context)
    }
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
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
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
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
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
