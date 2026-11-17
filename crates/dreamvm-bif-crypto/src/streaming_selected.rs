//! Selected lexical providers for `crypto.beam`'s streaming-hash NIF stubs.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::{
    CryptoHashNifErrorKind, YieldingBifContinuation, YieldingBifSeed, YieldingBifStart,
    YieldingBifStep, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{RegionSetNumber, ResourceRef};
use num_traits::ToPrimitive as _;

use crate::exception_map::{access_exception, install_exception, projection_exception};
use crate::streaming::{
    HashOrXofInner, HashStateFailure, HashStateResource, XofReaderInner, new_hash_state,
};

const XOF_BYTES_PER_SLICE: usize = 64 * 1024;

fn raise<'call>(call: &mut NativeCall<'call>, exception: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected crypto projection leaves the exception terminal available")
}

fn nif_error<'call>(error: CryptoHashNifErrorKind) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(NifErrorSeed { error }))
}

struct NifErrorSeed {
    error: CryptoHashNifErrorKind,
}

impl YieldingBifSeed for NifErrorSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(NifErrorContinuation { error: self.error }))
    }
}

struct NifErrorContinuation {
    error: CryptoHashNifErrorKind,
}

impl YieldingBifContinuation for NifErrorContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match context.raise_crypto_hash_nif_error(self.error) {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
            Err(error) => Err(error),
        }
    }
}

fn clone_state(args: BifArgs<'_>, index: usize) -> Result<HashOrXofInner, ExceptionSpec> {
    let projected = args
        .with_term_ref(index, |value| {
            value
                .with_resource(|resource| {
                    resource.with_downcast::<HashStateResource, _>(HashStateResource::clone_inner)
                })
                .map(|resource| resource.flatten())
        })
        .map_err(access_exception)?
        .map_err(projection_exception)?;
    match projected {
        Some(Ok(state)) => Ok(state),
        Some(Err(HashStateFailure::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Some(Err(HashStateFailure::Badarg)) | None => Err(ExceptionSpec::Badarg),
    }
}

struct HashStateYoungWriter {
    resource: ResourceRef,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for HashStateYoungWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (0, 1)
    }

    fn write(
        &mut self,
        context: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let word = context
            .cursor
            .alloc_resource_magic_reference(&self.resource)?;
        Ok(dreamvm_bif_traits::NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        let Self { resource } = *self;
        match dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.resource_magic_reference(resource)?;
            builder.select_result(value)
        }) {
            Ok(plan) => dreamvm_bif_traits::NativeYoungCursorFallback::Build(plan),
            Err(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::Capacity,
            ) => {
                dreamvm_bif_traits::NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit)
            }
            Err(_) => {
                dreamvm_bif_traits::NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic)
            }
        }
    }
}

fn return_resource<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    state: HashOrXofInner,
) -> NativeOutcome<'call> {
    let resource = HashStateResource::new(state).into_resource_ref();
    let mut resource = Some(resource);
    match call.try_return_young_cursor(args, || {
        Box::new(HashStateYoungWriter {
            resource: resource.take().expect("writer factory runs once"),
        })
    }) {
        Ok(Some(outcome)) => return outcome,
        Ok(None) => {}
        Err(rejection) => return raise(call, install_exception(rejection)),
    }
    let Some(resource) = resource else {
        return raise(call, ExceptionSpec::RustPanic);
    };
    match call.return_built(args, &[], move |builder| {
        let resource = builder.resource_magic_reference(resource)?;
        builder.select(resource)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

/// Selected private `crypto:hash_nif/2` leaf. OTP's `hash/2` wrapper converts
/// iodata to a binary and dispatches large inputs through the streaming NIFs.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_hash_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let algorithm = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(algorithm))) => algorithm,
        Ok(Ok(None)) => return nif_error(CryptoHashNifErrorKind::OneShotBadDigestType),
        Ok(Err(rejection)) => return raise(call, projection_exception(rejection)),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    let Some(mut state) = new_hash_state(algorithm.as_str()) else {
        return nif_error(CryptoHashNifErrorKind::OneShotBadDigestType);
    };
    match args.with_term_ref(1, |value| {
        value.with_binary_bytes(|data| state.update(data))
    }) {
        Ok(Ok(Some(()))) => {}
        Ok(Ok(None)) => return nif_error(CryptoHashNifErrorKind::OneShotNotIolist),
        Ok(Err(rejection)) => return raise(call, projection_exception(rejection)),
        Err(rejection) => return raise(call, access_exception(rejection)),
    }
    match state.finalize_default() {
        Ok(digest) => return_binary(call, args, digest),
        Err(HashStateFailure::Allocation) => raise(call, ExceptionSpec::SystemLimit),
        Err(HashStateFailure::Badarg) => raise(call, ExceptionSpec::Badarg),
    }
}

/// Selected private `crypto:hash_init_nif/1` leaf.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_init_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_hash_init_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let algorithm = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(algorithm))) => algorithm,
        Ok(Ok(None)) => return nif_error(CryptoHashNifErrorKind::InitBadDigestType),
        Ok(Err(rejection)) => return raise(call, projection_exception(rejection)),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    match new_hash_state(algorithm.as_str()) {
        Some(state) => return_resource(call, args, state),
        None => nif_error(CryptoHashNifErrorKind::InitBadDigestType),
    }
}

/// Selected private `crypto:hash_update_nif/2` leaf.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_update_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_hash_update_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // crypto.erl validates and chunks iodata before entering this private NIF.
    // The leaf therefore accepts a binary only and preserves hash.c's own
    // state-before-data validation order.
    let mut state = match clone_state(args, 0) {
        Ok(state) => state,
        Err(ExceptionSpec::Badarg) => return nif_error(CryptoHashNifErrorKind::UpdateBadState),
        Err(exception) => return raise(call, exception),
    };
    match args.with_term_ref(1, |value| {
        value.with_binary_bytes(|data| state.update(data))
    }) {
        Ok(Ok(Some(()))) => {}
        Ok(Ok(None)) => return raise(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return raise(call, projection_exception(rejection)),
        Err(rejection) => return raise(call, access_exception(rejection)),
    }
    return_resource(call, args, state)
}

/// Selected private `crypto:hash_final_nif/1` leaf.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_final_nif",
    arity = 1,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_hash_final_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let state = match clone_state(args, 0) {
        Ok(state) => state,
        Err(ExceptionSpec::Badarg) => return nif_error(CryptoHashNifErrorKind::FinalBadState),
        Err(exception) => return raise(call, exception),
    };
    match state.finalize_default() {
        Ok(digest) => return_binary(call, args, digest),
        Err(HashStateFailure::Allocation) => raise(call, ExceptionSpec::SystemLimit),
        Err(HashStateFailure::Badarg) => nif_error(CryptoHashNifErrorKind::FinalBadState),
    }
}

struct XofSeed;

impl YieldingBifSeed for XofSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [state, length] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(XofContinuation {
            phase: XofPhase::Arguments {
                state: *state,
                length: *length,
            },
            output: None,
        }))
    }
}

enum XofPhase {
    Arguments {
        state: YieldingRootId,
        length: YieldingRootId,
    },
    Output,
    Ready(Vec<u8>),
    Error(CryptoHashNifErrorKind),
    Done,
}

struct XofOutput {
    reader: XofReaderInner,
    remaining: usize,
    bytes: Vec<u8>,
}

impl XofOutput {
    fn advance(&mut self, budget: usize) -> Result<bool, YieldingResumeFailure> {
        let chunk = self.remaining.min(budget);
        self.bytes
            .try_reserve_exact(chunk)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let start = self.bytes.len();
        self.bytes.resize(start + chunk, 0);
        self.reader.read(&mut self.bytes[start..]);
        self.remaining -= chunk;
        Ok(self.remaining == 0)
    }
}

struct XofContinuation {
    phase: XofPhase,
    output: Option<XofOutput>,
}

impl XofContinuation {
    fn clone_state(
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Option<HashOrXofInner>, YieldingResumeFailure> {
        let Some(resource) = context.resource_ref(root)? else {
            return Ok(None);
        };
        if resource.type_name() != core::any::type_name::<HashStateResource>() {
            return Ok(None);
        }
        let Some(state) = resource.as_erased_any().downcast_ref::<HashStateResource>() else {
            return Ok(None);
        };
        match state.clone_inner() {
            Ok(state) => Ok(Some(state)),
            Err(HashStateFailure::Badarg) => Ok(None),
            Err(HashStateFailure::Allocation) => Err(YieldingResumeFailure::Allocation),
        }
    }

    fn length(
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Option<u32>, YieldingResumeFailure> {
        Ok(match context.number(root)? {
            Some(RegionSetNumber::Small(value)) => u32::try_from(value).ok(),
            Some(RegionSetNumber::BigInt(value)) => value.to_u32(),
            Some(RegionSetNumber::Float(_)) | None => None,
        })
    }

    fn reject_arguments(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        state: YieldingRootId,
        length: YieldingRootId,
        error: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        context.release_root(state)?;
        context.release_root(length)?;
        self.phase = XofPhase::Error(error);
        Ok(())
    }
}

impl YieldingBifContinuation for XofContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        loop {
            match &mut self.phase {
                XofPhase::Arguments { state, length } => {
                    if self.output.is_some() {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    let state_root = *state;
                    let length_root = *length;
                    let Some(state) = Self::clone_state(context, state_root)? else {
                        self.reject_arguments(
                            context,
                            state_root,
                            length_root,
                            CryptoHashNifErrorKind::XofBadState,
                        )?;
                        continue;
                    };
                    let Some(out_bits) = Self::length(context, length_root)? else {
                        self.reject_arguments(
                            context,
                            state_root,
                            length_root,
                            CryptoHashNifErrorKind::XofBadLength,
                        )?;
                        continue;
                    };
                    context.release_root(state_root)?;
                    context.release_root(length_root)?;
                    let out_len = (out_bits >> 3) as usize;
                    self.phase = match state {
                        HashOrXofInner::Fixed(hash) => {
                            let digest = hash.finalize();
                            if digest.len() != out_len {
                                XofPhase::Error(CryptoHashNifErrorKind::XofLowLevel)
                            } else {
                                XofPhase::Ready(digest)
                            }
                        }
                        HashOrXofInner::Xof(hash) => {
                            self.output = Some(XofOutput {
                                reader: hash.into_reader(),
                                remaining: out_len,
                                bytes: Vec::new(),
                            });
                            XofPhase::Output
                        }
                    };
                }
                XofPhase::Output => {
                    let finished = self
                        .output
                        .as_mut()
                        .ok_or(YieldingResumeFailure::BackendInvariant)?
                        .advance(XOF_BYTES_PER_SLICE)?;
                    if finished {
                        let mut output = self
                            .output
                            .take()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        self.phase = XofPhase::Ready(core::mem::take(&mut output.bytes));
                        continue;
                    }
                    return Ok(YieldingBifStep::Yielded {
                        reductions: u32::try_from(XOF_BYTES_PER_SLICE / 16).unwrap_or(u32::MAX),
                    });
                }
                XofPhase::Ready(_) => {
                    let XofPhase::Ready(bytes) =
                        core::mem::replace(&mut self.phase, XofPhase::Done)
                    else {
                        unreachable!()
                    };
                    let reductions = u32::try_from(bytes.len().div_ceil(16)).unwrap_or(u32::MAX);
                    let mut copy = Vec::new();
                    if copy.try_reserve_exact(bytes.len()).is_err() {
                        self.phase = XofPhase::Ready(bytes);
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    copy.extend_from_slice(&bytes);
                    let plan = match dreamvm_term::PreparedTermBuildPlan::build(
                        0,
                        move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let binary =
                                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                            builder.select_result(binary)
                        },
                    ) {
                        Ok(plan) => plan,
                        Err(_) => {
                            self.phase = XofPhase::Ready(bytes);
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                    };
                    if let Err(error) = context.return_prepared_term_plan(plan) {
                        if matches!(
                            error,
                            YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory
                        ) {
                            self.phase = XofPhase::Ready(bytes);
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        return Err(error);
                    }
                    return Ok(YieldingBifStep::Complete { reductions });
                }
                XofPhase::Error(error) => {
                    let mut continuation = NifErrorContinuation { error: *error };
                    match continuation.resume(context)? {
                        step @ YieldingBifStep::Yielded { .. } => return Ok(step),
                        step @ YieldingBifStep::Complete { .. } => {
                            self.phase = XofPhase::Done;
                            return Ok(step);
                        }
                        YieldingBifStep::BudgetExhausted { .. }
                        | YieldingBifStep::Trap { .. }
                        | YieldingBifStep::DisplayStringTrap { .. }
                        | YieldingBifStep::RegexTrap { .. }
                        | YieldingBifStep::BeamTailCall { .. } => {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                }
                XofPhase::Done => return Err(YieldingResumeFailure::BackendInvariant),
            }
        }
    }
}

/// Selected private `crypto:hash_final_xof_nif/2` leaf.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_final_xof_nif",
    arity = 2,
    cost = 0,
    charge_owner = "continuation",
    visibility = "private_nif"
)]
pub fn bif_hash_final_xof_nif_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(XofSeed))
}

#[cfg(test)]
mod tests {
    use dreamvm_error::{
        YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotId,
        YieldingMapSnapshotStep, YieldingResumeDestination, YieldingResumeTerminal,
    };

    use super::*;
    use crate::streaming::{XofStateInner, new_hash_state};

    #[derive(Default)]
    struct RefusingDestination {
        attempts: usize,
    }

    impl YieldingResumeDestination for RefusingDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(local_roots.is_empty());
            assert!(matches!(target, YieldingBuildTarget::Return));
            self.attempts += 1;
            if self.attempts == 1 {
                Err(YieldingResumeFailure::RootInventory)
            } else {
                Ok(())
            }
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::BackendInvariant)
        }
    }

    #[test]
    fn xof_output_uses_multiple_bounded_slices_without_replay() {
        let HashOrXofInner::Xof(XofStateInner::Shake128(hash)) =
            new_hash_state("shake128").expect("shake128 state")
        else {
            panic!("shake128 must create an XOF state")
        };
        let mut output = XofOutput {
            reader: XofStateInner::Shake128(hash).into_reader(),
            remaining: 17,
            bytes: Vec::new(),
        };
        assert!(!output.advance(7).expect("first bounded slice"));
        assert_eq!(output.bytes.len(), 7);
        assert!(!output.advance(7).expect("second bounded slice"));
        assert_eq!(output.bytes.len(), 14);
        assert!(output.advance(7).expect("terminal bounded slice"));
        assert_eq!(output.bytes.len(), 17);
        assert_eq!(output.remaining, 0);
    }

    #[test]
    fn xof_terminal_retains_canonical_bytes_across_refusal() {
        let expected = vec![1, 2, 3, 5, 8, 13];
        let mut continuation = XofContinuation {
            phase: XofPhase::Ready(expected.clone()),
            output: None,
        };
        let mut destination = RefusingDestination::default();

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context),
            Ok(YieldingBifStep::Yielded { reductions: 0 })
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert!(matches!(&continuation.phase, XofPhase::Ready(bytes) if bytes == &expected));
        assert_eq!(destination.attempts, 1);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context),
            Ok(YieldingBifStep::Complete { reductions: 1 })
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert!(matches!(continuation.phase, XofPhase::Done));
        assert_eq!(destination.attempts, 2);
    }
}
