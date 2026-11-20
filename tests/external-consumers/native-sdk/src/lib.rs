//! External compile and runtime proof for the one-dependency native SDK.

// Async bodies retain the canonical term and runtime effect graph across
// await points. Match the documented consumer compiler recursion budget.
#![recursion_limit = "256"]

use sdk::process::ServiceContext as SvcCtx;

use sdk::process::raw::Context as Ctx;

use sdk::bif::register_nif_interception;
use sdk::bif::{
    BifArgs, ExceptionSpec, NativeCall, NativeOutcome, RegionSetIntegerSignMagnitude,
    RegionSetListVisit, TermRefListItem, bif,
};
use sdk::codec::{
    BeamException, BuiltTerm, ConvError, DecodeCursor, DecodeProgress, EncodeContext,
    RegionSetTermBuildRejection,
};
use sdk::embed::{
    AppKeysLoadError, ApplicationBundle, ApplicationBundleError, BeamBootErrorNodeExt,
    BeamEnvironment, BeamEnvironmentError, BootError, BootExecError, ChildCommandInstallError,
    ChildCommandPolicyError, EmbeddedApplication, EpmdOwnership, EpmdStartError, EpmdStrategy,
    LocalClusterConfig, LocalClusterStartError, NamedNodeBootError, NamedNodeConfig,
    NativeImportTargets, NodeCoordError, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError,
    SchedulerRuntimeError, SchedulerTopology, SchedulerTopologyError, SpawnLimitError,
    VmConfigNodeExt,
};
use sdk::imports::{ImportError, beam_module};
use sdk::introspection::{IntrospectionError, MemoryStats, ProcessSummary};
use sdk::messaging::{Dest, NodeDownReason, NodeInfo, ReplyError, ReplyScopeError, ReplyTo, Sig};
use sdk::prelude::*;
use sdk::process::raw::{Action, Call, CallReply, EffectError, EtfTerm, GenServer};
use sdk::process::{
    AsyncCtx, AtomError, AtomInternError, AtomTableError, CallError, Child, CompileError,
    DetachedReplyError, ErlPid, EvalError, Fiber, FiberCallError, FiberEvalError,
    FiberMultiCallOutcome, FiberRecvTimeout, FiberTimeout, FiberUnroutableDest, IntoNodeDest, Mfa,
    MfaParseError, MultiCallOutcome, NodeDest, NodeDestError, Port, ProcessEffectError,
    ProcessMonitor, RecvTimeout, Ref, RegisteredNameOwner, ResolveError, SendError, ServiceStart,
    Shutdown, SpawnError, SpecError, SupervisorChildStartError, SupervisorOperationError,
    SupervisorStartError, ThreadCtx, TryRecvError, WaitError, atom,
};
use sdk::resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
    ResourceRef, ResourceState, resource,
};

register_nif_interception! {
    package: "native_sdk_consumer_nif",
    modules: ["Elixir.NativeSdkConsumer.Nif"],
    library: "native_sdk_consumer_nif",
    functions: [
        ECHO_BIF,
        INCREMENT_BIF,
        LIST_SIZE_BIF,
        BYTE_COUNT_BIF,
    ],
    load: already_loaded,
    verified: {
        version: "1.0.0",
        provenance: "native-sdk consumer fixture 1.0.0",
    },
}

/// Configure checked BEAM scheduler workers through the one-dependency facade.
pub fn multi_scheduler_config(total: usize) -> Result<VmConfig, SchedulerTopologyError> {
    Ok(VmConfig::new().scheduler_topology(SchedulerTopology::new(total)?))
}

/// Configure the checked per-VM atom admission limit through the facade.
pub fn atom_limit_config() -> Result<VmConfig, sdk::embed::AtomLimitError> {
    Ok(VmConfig::new().atom_limit(AtomLimit::new(65_536)?))
}

/// Fixed names and lifecycle effect types have one named process-module home.
pub fn process_facade_contract(
    error: ProcessEffectError,
    monitor: ProcessMonitor,
) -> (Atom, ProcessEffectError, ProcessMonitor) {
    (atom("native_sdk_consumer"), error, monitor)
}

/// Host destinations are value keys, including the VM scope of process handles.
pub fn index_node_destinations(
    process: &ProcessHandle,
    name: Atom,
) -> std::collections::HashSet<NodeDest> {
    [
        NodeDest::process(process.clone()),
        NodeDest::process(process.clone()),
        NodeDest::local_name(name),
    ]
    .into_iter()
    .collect()
}

/// Keep process-effect failures exhaustive in a one-dependency consumer.
pub fn classify_process_effect_error(error: &ProcessEffectError) -> &'static str {
    match error {
        ProcessEffectError::ProcessGone => "process_gone",
        ProcessEffectError::NoProcess => "no_process",
        ProcessEffectError::RemoteUnsupported => "remote_unsupported",
        ProcessEffectError::SignalUnsupported => "signal_unsupported",
        ProcessEffectError::UnroutableDestination => "unroutable_destination",
        ProcessEffectError::VmStopped => "vm_stopped",
        ProcessEffectError::ReplyScope(_) => "reply_scope",
        ProcessEffectError::EncodingUnavailable => "encoding_unavailable",
    }
}

/// Subscribe from each public process home without reaching through the SDK.
pub async fn trap_winch_async(ctx: &mut AsyncCtx) -> Result<(), ProcessEffectError> {
    ctx.trap_signal(Sig::Winch).await
}

/// Subscribe a thread process to window-change signals.
pub fn trap_winch_thread(ctx: &mut ThreadCtx) -> Result<(), ProcessEffectError> {
    ctx.trap_signal(Sig::Winch)
}

/// Subscribe a fiber process to window-change signals.
pub fn trap_winch_fiber(fiber: &mut Fiber<'_>) -> Result<(), ProcessEffectError> {
    fiber.trap_signal(Sig::Winch)
}

/// Send the same typed direct-exit effect from every public process home.
pub async fn exit_async(ctx: &mut AsyncCtx, target: Pid) -> Result<(), ProcessEffectError> {
    ctx.exit(target, (atom("shutdown"), 42_i64)).await
}

/// Send the fixture exit reason from a thread process.
pub fn exit_thread(ctx: &mut ThreadCtx, target: Pid) -> Result<(), ProcessEffectError> {
    ctx.exit(target, (atom("shutdown"), 42_i64))
}

/// Send the fixture exit reason from a fiber process.
pub fn exit_fiber(fiber: &mut Fiber<'_>, target: Pid) -> Result<(), ProcessEffectError> {
    fiber.exit(target, (atom("shutdown"), 42_i64))
}

/// Monitor cleanup keeps the same canonical identity on typed callbacks.
pub fn typed_callback_monitor(
    context: &mut SvcCtx<'_>,
    target: Pid,
) -> Result<ProcessMonitor, ProcessEffectError> {
    let monitor = context.monitor(target)?;
    context.demonitor(&monitor)?;
    Ok(monitor)
}

/// Raw callbacks use the canonical `Ref` carried by the ETF `DOWN` tuple.
pub fn raw_callback_monitor(context: &mut Ctx<'_>, target: ErlPid) -> Result<Ref, EffectError> {
    let monitor = context.monitor(target)?;
    context.demonitor(&monitor)?;
    Ok(monitor)
}

/// Build the checked VM and per-service pending-work API through the renamed
/// public facade.
pub fn pending_work_facade_contract() -> (VmConfig, ServiceSpec, ServiceStart, Child) {
    let vm_limits = PendingWorkLimits::new()
        .try_with_pending_messages(1_024)
        .expect("valid SDK limit");
    let service_limits = PendingWorkLimits::new()
        .try_with_pending_signals(128)
        .expect("valid SDK limit");
    let spec = ServiceSpec::typed(|| Counter { calls: 0 })
        .registered(atom("sdk_counter"))
        .pending_work_limits(service_limits);
    (
        VmConfig::new().pending_work_limits(vm_limits),
        spec.clone(),
        ServiceStart::typed(Counter { calls: 0 }).registered(atom("sdk_counter_once")),
        Child::service(atom("counter_slot"), spec)
            .shutdown(Shutdown::Timeout(std::time::Duration::from_secs(5))),
    )
}

/// Configure the bounded late-reply cleanup registry through the SDK facade.
pub fn distributed_spawn_cleanup_budget() -> VmConfig {
    VmConfig::new().distributed_spawn_cleanup_limit(
        DistributedSpawnCleanupLimit::new(256).expect("non-zero cleanup limit"),
    )
}

/// Async service initialization remains available through the curated facade.
pub fn async_service_facade_contract() -> (ServiceSpec, Child) {
    let spec = ServiceSpec::typed_async_with_init_timeout(
        |_| Box::pin(async { Counter { calls: 0 } }),
        std::time::Duration::from_secs(5),
    )
    .registered(atom("async_sdk_counter"));
    (
        spec.clone(),
        Child::service(atom("async_counter_slot"), spec),
    )
}

/// Classify every public process-start failure without parsing display text.
pub fn classify_spawn_error(error: &SpawnError) -> &'static str {
    match error {
        SpawnError::VmStopped => "vm_stopped",
        SpawnError::AlreadyStarted {
            existing: RegisteredNameOwner::Pid(_),
            ..
        } => "pid_already_started",
        SpawnError::AlreadyStarted {
            existing: RegisteredNameOwner::Port(_),
            ..
        } => "port_already_started",
        SpawnError::InitFailed { .. } => "init_failed",
        SpawnError::InitTimeout { .. } => "init_timeout",
        SpawnError::InitInterrupted => "init_interrupted",
        SpawnError::ThreadPoolSaturated { .. } => "thread_pool_saturated",
        SpawnError::ProcessLimitReached => "process_limit_reached",
        SpawnError::ThreadCreation { .. } => "thread_creation",
        SpawnError::FiberStackAllocation { .. } => "fiber_stack_allocation",
        SpawnError::FactoryPanicked { .. } => "factory_panicked",
        SpawnError::ForeignProcessHandle { .. } => "foreign_process_handle",
        SpawnError::UnverifiedProcessHandle { .. } => "unverified_process_handle",
        SpawnError::LinkParentGone => "link_parent_gone",
        SpawnError::Other { .. } => "other",
    }
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "echo",
    arity = 1,
    cost = 1
)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("echo publishes its exact lexical argument once")
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "increment",
    arity = 1,
    cost = 1
)]
fn increment<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let value = match args.with_term_ref(0, |term| term.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => value,
        Ok(Ok(_)) => return call.raise(ExceptionSpec::Badarg).expect("one terminal"),
        _ => return call.raise(ExceptionSpec::RustPanic).expect("one terminal"),
    };
    let Some(value) = value.checked_add(1) else {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    };
    call.return_built(args, &[], move |builder| {
        let value = builder.unsigned_integer(value)?;
        builder.select(value)
    })
    .expect("install exact unsigned result")
}

/// Read the executing native process identity from its current context.
pub fn current_process_from_context(context: &AsyncCtx) -> Pid {
    context.self_pid()
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "list_size",
    arity = 1,
    cost = "len(arg1)"
)]
fn list_size<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let result = args.with_term_ref(0, |value| {
        let mut valid = true;
        let visited = value.visit_list(usize::MAX, |item| {
            valid = match item {
                TermRefListItem::Element(item) => matches!(
                    item.integer_sign_magnitude(),
                    Ok(RegionSetIntegerSignMagnitude::Nonnegative(_))
                ),
                TermRefListItem::ImproperTail(_) => false,
            };
            valid
        });
        visited.map(|visited| match visited {
            RegionSetListVisit::Proper { elements } if valid => Some(elements),
            _ => None,
        })
    });
    match result {
        Ok(Ok(Some(length))) => call
            .return_built(args, &[], move |builder| {
                let result = builder.unsigned_integer(length as u64)?;
                builder.select(result)
            })
            .expect("install validated list length"),
        Ok(Ok(None)) => call.raise(ExceptionSpec::Badarg).expect("one terminal"),
        _ => call.raise(ExceptionSpec::RustPanic).expect("one terminal"),
    }
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "byte_count",
    arity = 1,
    cost = 10
)]
fn byte_count<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    match args.with_term_ref(0, |value| value.with_binary_bytes(|bytes| bytes.len())) {
        Ok(Ok(Some(length))) => call
            .return_built(args, &[], move |builder| {
                let result = builder.unsigned_integer(length as u64)?;
                builder.select(result)
            })
            .expect("install binary byte count"),
        Ok(Ok(None)) => call.raise(ExceptionSpec::Badarg).expect("one terminal"),
        _ => call.raise(ExceptionSpec::RustPanic).expect("one terminal"),
    }
}

/// Configure an application archive using only the one-dependency SDK facade.
/// The bytes are the canonical archive emitted by DREAM's assembly tooling.
pub fn configure_application_bundle(
    otp_bytes: &'static [u8],
    application_bytes: &'static [u8],
    dependency_bytes: &'static [u8],
) -> Result<VmConfig, Box<dyn std::error::Error>> {
    let application = EmbeddedApplication::from_zip_bytes("consumer", "1.0.0", application_bytes)?;
    let dependency =
        EmbeddedApplication::from_zip_bytes("consumer_dependency", "2.0.0", dependency_bytes)?;
    let applications = ApplicationBundle::new([application, dependency])?;
    let bundle = RuntimeBundle::otp(otp_bytes, applications)?;
    Ok(VmConfig::new()
        .runtime_bundle(bundle)
        .start_application("consumer"))
}

/// Every runtime profile is constructible through the one-dependency facade.
pub fn configure_profiles(
    otp: &'static [u8],
    elixir: &'static [u8],
) -> Result<[VmConfig; 3], RuntimeBundleError> {
    Ok([
        VmConfig::new().runtime_bundle(RuntimeBundle::minimal(ApplicationBundle::empty())),
        VmConfig::new().runtime_bundle(RuntimeBundle::otp(otp, ApplicationBundle::empty())?),
        VmConfig::new().runtime_bundle(RuntimeBundle::elixir(
            otp,
            elixir,
            ApplicationBundle::empty(),
        )?),
    ])
}

/// Every BEAM environment source is available through the one-dependency SDK.
pub fn configure_environments() -> Result<[VmConfig; 3], BeamEnvironmentError> {
    Ok([
        VmConfig::new().beam_environment(BeamEnvironment::host_snapshot()),
        VmConfig::new().beam_environment(BeamEnvironment::empty()),
        VmConfig::new().beam_environment(BeamEnvironment::from_pairs([
            ("APP_MODE", "test"),
            ("LANG", "C"),
        ])?),
    ])
}

/// Native import validation is configurable per embedded VM.
pub fn configure_strict_imports() -> VmConfig {
    VmConfig::new().strict_imports(true)
}

/// Filesystem library roots remain typed through the public facade.
pub fn configure_library_dirs() -> VmConfig {
    VmConfig::new()
        .library_dir("/opt/dream/lib")
        .library_dirs(["/opt/otp/lib", "/opt/elixir/lib"])
}

/// Embedded node identity is configurable through the one-dependency SDK.
pub fn configure_named_node() -> VmConfig {
    VmConfig::new().named_node(
        NamedNodeConfig::new(
            NodeName::parse("consumer@127.0.0.1").expect("valid node name"),
            "consumer-cookie",
        )
        .epmd(
            EpmdStrategy::External,
            std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
        ),
    )
}

/// A full-mesh local cluster is configurable through the one-dependency SDK.
pub fn configure_local_cluster() -> LocalClusterConfig {
    LocalClusterConfig::new("consumer-cluster-cookie")
        .node(
            NodeName::parse("consumer_a@127.0.0.1").expect("valid node name"),
            VmConfig::new(),
        )
        .node(
            NodeName::parse("consumer_b@127.0.0.1").expect("valid node name"),
            VmConfig::new(),
        )
}

/// Distribution ownership returned by a running cluster stays inspectable
/// without depending on the node implementation crate.
pub fn classify_epmd_ownership(ownership: EpmdOwnership) -> &'static str {
    match ownership {
        EpmdOwnership::Embedded => "embedded",
        EpmdOwnership::External => "external",
    }
}

/// Retain the structured EPMD source behind cluster startup.
pub fn local_cluster_epmd_source(error: &LocalClusterStartError) -> Option<&EpmdStartError> {
    match error {
        LocalClusterStartError::Epmd { source } => Some(source),
        _ => None,
    }
}

/// Retain the coordinator source and endpoint context behind a failed mesh dial.
pub fn local_cluster_connect_source(
    error: &LocalClusterStartError,
) -> Option<(&str, &str, &NodeCoordError)> {
    match error {
        LocalClusterStartError::Connect { from, to, source } => {
            Some((from.as_str(), to.as_str(), source))
        }
        _ => None,
    }
}

/// Named-node process admission remains a typed, matchable startup failure.
pub fn named_node_process_limit(error: &NamedNodeBootError) -> Option<&SpawnLimitError> {
    match error {
        NamedNodeBootError::ProcessLimit(source) => Some(source),
        _ => None,
    }
}

/// Named-node EPMD and coordinator failures preserve their concrete sources.
pub fn named_node_distribution_source(error: &NamedNodeBootError) -> &'static str {
    match error {
        NamedNodeBootError::Epmd(source) => match source {
            EpmdStartError::Bind { .. } => "epmd_bind",
            EpmdStartError::LocalAddress { .. } => "epmd_local_address",
        },
        NamedNodeBootError::Node(source) => match source {
            NodeCoordError::ConnectFailed { .. } => "connect_failed",
            NodeCoordError::NoConnection { .. } => "no_connection",
            _ => "node",
        },
        _ => "other",
    }
}

/// Typed request carrying a sequence through the SDK service fixture.
#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Pong)]
pub struct Ping {
    /// Sequence copied into the reply.
    pub sequence: u64,
}

/// Typed response returned by the SDK service fixture.
#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct Pong {
    /// Sequence copied from the request.
    pub sequence: u64,
}

/// Raw request whose integer value is added to service state.
#[derive(Clone, Debug, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
pub struct RawAdd {
    /// Integer added to the current service state.
    pub value: i64,
}

/// A hand-written codec impl must be possible through the facade alone.
/// Transparent wrappers can delegate to an existing `Encode` implementation;
/// structured protocols should normally use the derive above.
pub struct ManualPong(pub Pong);

impl Encode for ManualPong {
    fn owned_role_count(&self) -> usize {
        self.0.owned_role_count()
    }
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.0.encode(context)
    }
}

/// An open typed protocol uses the same current codec as service replies.
#[derive(Encode)]
#[term(tuple, tag = "round_trip")]
pub struct RoundTrip<'a, T> {
    /// Value encoded at actual scheduler admission.
    pub value: &'a T,
}
impl<T: Encode + Decode> Request for RoundTrip<'_, T> {
    type Reply = T;
}

/// A caller may validate an open reply against a separate typed contract.
pub struct DecodeAs<T, R> {
    value: T,
    reply: std::marker::PhantomData<fn() -> R>,
}
impl<T: Encode, R> Encode for DecodeAs<T, R> {
    fn owned_role_count(&self) -> usize {
        self.value.owned_role_count()
    }
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        RoundTrip { value: &self.value }.encode(context)
    }
}
impl<T: Encode, R: Encode + Decode> Request for DecodeAs<T, R> {
    type Reply = R;
}

/// Round-trip a protocol through an admitted ETF service, including decode.
pub fn round_trip<T: Encode + Decode + Send + 'static>(
    service: &ProcessHandle,
    value: T,
) -> Result<T, CallError> {
    decode_as(service, value)
}

/// Decode the admitted reply without constructing an off-VM term owner.
pub fn decode_as<T: Encode + Send + 'static, R: Encode + Decode + 'static>(
    service: &ProcessHandle,
    value: T,
) -> Result<R, CallError> {
    service.call_blocking(
        DecodeAs {
            value,
            reply: std::marker::PhantomData,
        },
        std::time::Duration::from_secs(2),
    )
}

/// Detached work can answer only through the VM that received the call.
pub async fn reply_from_detached_work(
    node: &Node,
    from: ReplyTo,
    value: Pong,
) -> Result<(), DetachedReplyError> {
    node.reply(from, value).await
}

/// A synchronous host uses the explicit blocking twin.
pub fn reply_from_detached_work_blocking(
    node: &Node,
    from: ReplyTo,
    value: Pong,
) -> Result<(), DetachedReplyError> {
    node.reply_blocking(from, value)
}

/// Return an arbitrary open graph through the lexical argument boundary.
#[bif(
    module = "native_sdk_consumer",
    name = "detach_open_term",
    arity = 1,
    cost = 1
)]
fn detach_open_term<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("retain exact open argument")
}

/// Generic protocol types receive their codec bounds from the facade derives.
#[derive(Debug, Decode, Encode)]
pub struct Envelope<T> {
    /// Generic protocol payload.
    pub value: T,
}

/// A wrapper can own its wire contract without requiring its marker type to
/// implement the codec.
pub struct WireMarker<T>(std::marker::PhantomData<fn() -> T>);

impl<T> Encode for WireMarker<T> {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        ().encode(context)
    }
}

impl<T> Decode for WireMarker<T> {
    type State = <() as Decode>::State;
    fn begin_decode() -> Self::State {
        <()>::begin_decode()
    }
    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        match <()>::resume_decode(state, cursor, work_budget) {
            DecodeProgress::Pending { work_charged } => DecodeProgress::Pending { work_charged },
            DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            DecodeProgress::Ready {
                value: (),
                work_charged,
            } => DecodeProgress::Ready {
                value: Self(std::marker::PhantomData),
                work_charged,
            },
            DecodeProgress::Failed {
                error,
                work_charged,
            } => DecodeProgress::Failed {
                error,
                work_charged,
            },
            DecodeProgress::Rejected {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
        }
    }
}

/// Marker proving generic derives do not require unused codec bounds.
pub struct MarkerWithoutCodec;

/// Envelope whose wire field supplies the only required codec bound.
#[derive(Decode, Encode)]
pub struct FieldBoundEnvelope<T> {
    /// Marker wrapper with an unconditional wire contract.
    pub marker: WireMarker<T>,
}

/// Exercise field-based codec bounds through an actual service transaction.
pub fn field_bound_derive_contract(service: &ProcessHandle) -> Result<(), CallError> {
    let value = FieldBoundEnvelope::<MarkerWithoutCodec> {
        marker: WireMarker(std::marker::PhantomData),
    };
    let _: FieldBoundEnvelope<MarkerWithoutCodec> = round_trip(service, value)?;
    Ok(())
}

/// Nested numeric rows used to verify structured conversion paths.
#[derive(Debug, Decode, Encode)]
pub struct NestedNumbers {
    /// Rows whose map values must decode as unsigned integers.
    pub rows: Vec<std::collections::HashMap<String, u64>>,
}

/// Byte lists require an acknowledgement so they cannot be mistaken for
/// binaries in a derived mixed-language protocol.
#[derive(Clone, Debug, PartialEq, Decode, Encode)]
pub struct ByteShapes {
    /// Binary wire field.
    pub binary: Bytes,
    /// Explicit proper-list byte field.
    #[term(byte_list)]
    pub byte_list: Vec<u8>,
}

/// Turning borrowed bytes into a BEAM binary makes the copy explicit.
pub fn binary_from_borrowed(bytes: &[u8]) -> Bytes {
    Bytes::copy_from_slice(bytes)
}

/// Binary wrappers retain ordinary Rust borrowed-slice map lookup.
pub fn lookup_binary<'a>(
    binaries: &'a std::collections::HashMap<Bytes, u64>,
    key: &[u8],
) -> Option<&'a u64> {
    binaries.get(key)
}

/// Typed imports from the BEAM `erlang` module.
#[beam_module("erlang")]
pub mod beam {
    /// Return the length of a proper list.
    #[import]
    pub fn length(value: Vec<u64>) -> u64;

    /// Return the absolute value through an isolated BEAM entry.
    #[import]
    pub fn abs(value: i64) -> i64;
}

/// A borrowed non-Send argument is consumed before process execution begins.
pub struct BorrowedImportValue<'a>(pub &'a std::rc::Rc<i64>);

impl Encode for BorrowedImportValue<'_> {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.0.as_ref().encode(context)
    }
}

/// Generated calls retain the original native process instead of using Node.
#[beam_module("erlang")]
pub mod beam_process {
    /// Return the absolute value under the exclusive process context.
    #[import(process)]
    pub fn abs(value: BorrowedImportValue<'_>) -> i64;
}

/// Neither the local Rc nor its borrowed argument follows the Send future.
pub fn beam_process_abs(
    context: &mut AsyncCtx,
) -> impl std::future::Future<Output = Result<i64, ImportError>> + Send + '_ {
    let value = std::rc::Rc::new(-7);
    let pending = beam_process::abs(context, BorrowedImportValue(&value));
    drop(value);
    pending
}

/// The blocking generated call uses the original Thread process endpoint.
pub fn beam_process_abs_blocking(context: &mut ThreadCtx) -> Result<i64, ImportError> {
    let value = std::rc::Rc::new(-7);
    beam_process::abs_blocking(context, BorrowedImportValue(&value))
}

/// Prepared service calls retain no borrowed callback context or Rc source.
pub fn prepare_borrowed_service_import(
    context: &mut SvcCtx<'_>,
) -> Result<sdk::imports::ProcessImport<i64>, sdk::imports::ImportError> {
    let value = std::rc::Rc::new(-42_i64);
    let prepared = beam_process::abs_prepare(context, BorrowedImportValue(&value));
    drop(value);
    prepared
}

struct BorrowedServiceRequest<'a> {
    values: &'a Vec<u64>,
    local: std::rc::Rc<()>,
}
impl Encode for BorrowedServiceRequest<'_> {
    fn encode<'build>(
        &self,
        context: &mut sdk::codec::EncodeContext<'build, '_>,
    ) -> Result<sdk::codec::BuiltTerm<'build>, sdk::codec::RegionSetTermBuildRejection> {
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        (atom("inspect"), self.values).encode(context)
    }
}
impl Request for BorrowedServiceRequest<'_> {
    type Reply = (Pid, u64);
}

/// A Thread call encodes a borrowed request on its original OS thread.
pub fn call_from_thread_with_borrowed_input(
    context: &mut ThreadCtx,
    target: Pid,
) -> Result<(Pid, u64), sdk::process::ProcessCallError> {
    let values = vec![20, 22];
    context.call(
        target,
        BorrowedServiceRequest {
            values: &values,
            local: std::rc::Rc::new(()),
        },
        std::time::Duration::from_secs(2),
    )
}

/// An initializer releases its borrowed source before retaining a Send future.
pub fn call_from_init_with_borrowed_input<'ctx>(
    context: &'ctx mut sdk::process::ServiceInitContext,
    target: Pid,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<(Pid, u64), sdk::process::ProcessCallError>>
            + Send
            + 'ctx,
    >,
> {
    let values = vec![20, 22];
    let call = context.call(
        target,
        BorrowedServiceRequest {
            values: &values,
            local: std::rc::Rc::new(()),
        },
        std::time::Duration::from_secs(2),
    );
    drop(values);
    call
}

/// Await a generated typed import without blocking a Tokio worker.
pub async fn beam_length(
    node: &Node,
    values: Vec<u64>,
    timeout: std::time::Duration,
) -> Result<u64, ImportError> {
    beam::length(node, values, timeout).await
}

/// Call the same generated import from a synchronous host context.
///
/// Ordinary OS threads and `tokio::task::spawn_blocking` run directly. A
/// multi-thread Tokio task hands its worker off; a current-thread runtime or
/// DREAM scheduler/fiber rejects the blocking call.
pub fn beam_length_blocking(
    node: &Node,
    values: Vec<u64>,
    timeout: std::time::Duration,
) -> Result<u64, ImportError> {
    beam::length_blocking(node, values, timeout)
}

/// Call the same generated import while parking a scheduler fiber.
pub fn beam_length_from_fiber(
    fiber: &mut Fiber<'_>,
    values: Vec<u64>,
    timeout: std::time::Duration,
) -> Result<u64, ImportError> {
    beam::length_fiber(fiber, values, timeout)
}

/// Evaluate a dynamic MFA whose argument and reply shapes are not fixed by a
/// Rust protocol type.
pub async fn eval_open_terms(
    node: &Node,
    module: &str,
    function: &str,
    args: Vec<OwnedTerm>,
    timeout: std::time::Duration,
) -> Result<OwnedTerm, EvalError> {
    node.eval_terms(module, function, args, timeout).await
}

/// Reuse a canonical callable identity across async term-level calls.
pub async fn eval_open_terms_mfa(
    node: &Node,
    target: &Mfa,
    args: Vec<OwnedTerm>,
    timeout: std::time::Duration,
) -> Result<OwnedTerm, EvalError> {
    node.eval_terms_mfa(target, args, timeout).await
}

/// Reuse the same target with the decoded async call form.
pub async fn eval_mfa_typed(
    node: &Node,
    target: &Mfa,
    values: &[i64],
    timeout: std::time::Duration,
) -> Result<i64, EvalError> {
    node.eval_mfa(target, values, timeout).await
}

/// Exercise the typed-target surface in its blocking typed and term forms.
pub fn eval_mfa_from_thread(
    node: &Node,
    target: &Mfa,
    values: &[i64],
    terms: Vec<OwnedTerm>,
    timeout: std::time::Duration,
) -> Result<(i64, OwnedTerm), EvalError> {
    let typed = node.eval_mfa_blocking(target, values, timeout)?;
    let open = node.eval_terms_mfa_blocking(target, terms, timeout)?;
    Ok((typed, open))
}

/// Exercise both fiber typed-target forms through the facade alone.
pub fn eval_mfa_from_fiber(
    fiber: &mut Fiber<'_>,
    target: &Mfa,
    values: &[i64],
    terms: Vec<OwnedTerm>,
    timeout: std::time::Duration,
) -> Result<(i64, OwnedTerm), FiberEvalError> {
    let typed = fiber.eval_mfa(target, values, timeout)?;
    let open = fiber.eval_terms_mfa(target, terms, timeout)?;
    Ok((typed, open))
}

/// Build both public fiber timeout forms without naming the lower fiber crate.
pub fn fiber_timeout_contract(duration: std::time::Duration) -> (FiberTimeout, FiberTimeout) {
    (duration.into(), FiberTimeout::infinity())
}

/// Use the same receive-deadline verb as the async and thread process homes.
pub fn receive_from_fiber_with_timeout<T: Decode>(
    fiber: &mut Fiber<'_>,
    timeout: std::time::Duration,
) -> Result<Delivery<T>, FiberRecvTimeout> {
    fiber.recv_timeout(timeout)
}

/// Read application configuration through the existing isolated BEAM query.
pub async fn application_pool_size(
    node: &Node,
    timeout: std::time::Duration,
) -> Result<OwnedTerm, EvalError> {
    node.eval_terms(
        "application",
        "get_env",
        vec![
            OwnedTerm::portable_atom(atom("native_sdk_consumer")),
            OwnedTerm::portable_atom(atom("pool_size")),
        ],
        timeout,
    )
    .await
}

/// Resource used to prove owner-bound SDK resource operations.
#[resource(name = "native_sdk_consumer_cache")]
pub struct Cache;

impl OnOwnerDown for Cache {
    fn on_owner_down(&self, _owner: &Pid) {}
}

/// Allocate a cache resource owned by the supplied capability.
pub fn make_owned_cache(owner: &ResourceOwner) -> Result<Resource<Cache>, ResourceOwnerError> {
    Resource::new_owned(Cache, owner)
}

/// Capture the resource owner of the current native process.
pub fn capture_resource_owner() -> Result<ResourceOwner, ResourceOwnerError> {
    ResourceOwner::current()
}

/// Erase a typed cache resource into its public untyped reference.
pub fn erase_cache(resource: &Resource<Cache>) -> ResourceRef {
    resource.as_resource_ref()
}

/// Read a cache resource through its guarded typed value.
pub fn read_cache(resource: &Resource<Cache>) -> Result<(), ResourceError> {
    resource.with_value(|_| ())
}

/// Compile proof for the complete public resource-state contract.
pub fn assert_resource_contract<T: ResourceState + NifResource>() {}

/// Canonical process identities exposed together through the SDK.
#[derive(Clone, Debug, Decode, Encode)]
pub struct ProcessIdentity {
    /// Process identifier.
    pub pid: Pid,
    /// Reference identifier.
    pub reference: Ref,
    /// Port identifier.
    pub port: Port,
}

/// Convert a spawned process handle into a node destination.
pub fn spawned_process_as_destination(process: ProcessHandle) -> NodeDest {
    process.into_node_dest()
}

/// A one-dependency consumer can inspect a multi-call outcome without naming
/// the lower host-runtime crate.
pub fn inspect_multi_call<T>(outcome: MultiCallOutcome<T>) -> (NodeDest, Result<T, CallError>) {
    outcome.into_parts()
}

/// A one-dependency consumer can inspect the fiber-specific ordered outcome
/// without naming the lower fiber crate.
pub fn inspect_fiber_multi_call<T>(
    outcome: FiberMultiCallOutcome<T>,
) -> (Pid, Result<T, FiberCallError>) {
    outcome.into_parts()
}

/// Send a typed request directly to a spawned process handle.
pub async fn send_to_spawned(process: &ProcessHandle, message: &Ping) -> Result<(), SendError> {
    process.send(message.clone()).await
}

/// Arm the async process home's scheduler timer through the renamed facade.
pub async fn schedule_async_tick(
    ctx: &mut AsyncCtx,
    delay: std::time::Duration,
) -> Result<Ref, ProcessEffectError> {
    ctx.send_after(ctx.self_pid(), delay, ()).await
}

/// Receive with one SDK-owned async mailbox deadline.
pub async fn receive_async_with_timeout<T: Decode>(
    ctx: &mut AsyncCtx,
    timeout: std::time::Duration,
) -> Result<Delivery<T>, RecvTimeout> {
    ctx.recv_timeout(timeout).await
}

/// Arm the thread process home's scheduler timer through the renamed facade.
pub fn schedule_thread_tick(
    ctx: &mut ThreadCtx,
    delay: std::time::Duration,
) -> Result<Ref, ProcessEffectError> {
    ctx.send_after(ctx.self_pid(), delay, ())
}

/// Await a point-in-time process summary without blocking the host task.
pub async fn process_summary(
    process: &ProcessHandle,
) -> Result<Option<ProcessSummary>, IntrospectionError> {
    process.summary().await
}

/// Read the same process summary from a synchronous host context.
pub fn process_summary_blocking(
    process: &ProcessHandle,
) -> Result<Option<ProcessSummary>, IntrospectionError> {
    process.summary_blocking()
}

/// Await a process's exact BEAM monitor reason through the one-crate SDK.
pub async fn wait_for_process(process: &ProcessHandle) -> Result<OwnedTerm, WaitError> {
    process.wait().await
}

/// Await a process with one deadline covering monitor setup and exit delivery.
pub async fn wait_for_process_timeout(
    process: &ProcessHandle,
    timeout: std::time::Duration,
) -> Result<OwnedTerm, WaitError> {
    process.wait_timeout(timeout).await
}

/// Blocking lifecycle wait for an ordinary host thread.
pub fn wait_for_process_blocking(process: &ProcessHandle) -> Result<OwnedTerm, WaitError> {
    process.wait_blocking()
}

/// Bounded lifecycle wait for an ordinary host thread.
pub fn wait_for_process_timeout_blocking(
    process: &ProcessHandle,
    timeout: std::time::Duration,
) -> Result<OwnedTerm, WaitError> {
    process.wait_timeout_blocking(timeout)
}

/// Await node-wide process memory totals.
pub async fn process_memory(node: &Node) -> Result<MemoryStats, IntrospectionError> {
    node.memory_stats().await
}

/// Read node-wide process memory totals from a synchronous host context.
pub fn process_memory_blocking(node: &Node) -> Result<MemoryStats, IntrospectionError> {
    node.memory_stats_blocking()
}

/// Extract the source pid from an exit delivery.
pub fn exited_pid(delivery: Delivery<Ping>) -> Option<Pid> {
    match delivery {
        Delivery::Exit { pid, .. } => Some(pid),
        _ => None,
    }
}

/// Extract the monitor reference from a down delivery.
pub fn monitor_ref(delivery: Delivery<Ping>) -> Option<Ref> {
    match delivery {
        Delivery::Down { mref, .. } => Some(mref),
        _ => None,
    }
}

/// Every open-world mailbox value uses the same SDK-owned term type.
pub fn detached_delivery_value(delivery: &Delivery<Ping>) -> Option<&OwnedTerm> {
    match delivery {
        Delivery::Down { reason, .. } | Delivery::Exit { reason, .. } => Some(reason),
        Delivery::PgJoin { group, .. } | Delivery::PgLeave { group, .. } => Some(group),
        Delivery::Foreign(term) => Some(term),
        _ => None,
    }
}

/// Inspect whether a destination retains a selected open name recipe.
pub fn destination_has_open_name(destination: &Dest) -> bool {
    matches!(destination, Dest::Global(_) | Dest::Via(_, _))
}

/// Inspect whether a node destination retains a selected open name document.
pub fn node_destination_has_open_name(destination: &NodeDest) -> bool {
    destination.as_global().is_some() || destination.as_via().is_some()
}

/// Borrow an open node-down reason that the SDK does not classify.
pub fn unknown_node_down_reason(info: &NodeInfo) -> Option<&OwnedTerm> {
    match &info.reason {
        Some(NodeDownReason::Foreign(reason)) => Some(reason),
        _ => None,
    }
}

/// Borrow the server exit reason from a failed fiber call.
pub fn fiber_server_down_reason(error: &FiberCallError) -> Option<&OwnedTerm> {
    match error {
        FiberCallError::ServerDown(reason) => Some(reason),
        _ => None,
    }
}

/// Compile proof that SDK error types implement the standard error contract.
pub fn assert_public_error_contracts() {
    fn assert_error<E: std::error::Error>() {}

    assert_error::<ApplicationBundleError>();
    assert_error::<AppKeysLoadError>();
    assert_error::<AtomError>();
    assert_error::<AtomInternError>();
    assert_error::<AtomTableError>();
    assert_error::<BeamEnvironmentError>();
    assert_error::<BeamException>();
    assert_error::<BootError>();
    assert_error::<BootExecError>();
    assert_error::<CallError>();
    assert_error::<ChildCommandInstallError>();
    assert_error::<ChildCommandPolicyError>();
    assert_error::<CompileError>();
    assert_error::<ConvError>();
    assert_error::<DetachedReplyError>();
    assert_error::<EvalError>();
    assert_error::<EpmdStartError>();
    assert_error::<FiberCallError>();
    assert_error::<FiberEvalError>();
    assert_error::<FiberRecvTimeout>();
    assert_error::<FiberUnroutableDest>();
    assert_error::<ImportError>();
    assert_error::<IntrospectionError>();
    assert_error::<LocalClusterStartError>();
    assert_error::<MfaParseError>();
    assert_error::<NamedNodeBootError>();
    assert_error::<NodeCoordError>();
    assert_error::<NodeDestError>();
    assert_error::<ProcessEffectError>();
    assert_error::<RecvTimeout>();
    assert_error::<ReplyError>();
    assert_error::<ReplyScopeError>();
    assert_error::<ResolveError>();
    assert_error::<ResourceError>();
    assert_error::<RuntimeArchiveError>();
    assert_error::<RuntimeBundleError>();
    assert_error::<SchedulerRuntimeError>();
    assert_error::<SendError>();
    assert_error::<ShutdownError>();
    assert_error::<SpawnError>();
    assert_error::<SpawnLimitError>();
    assert_error::<SpecError>();
    assert_error::<SupervisorChildStartError>();
    assert_error::<SupervisorOperationError>();
    assert_error::<SupervisorStartError>();
    assert_error::<TryRecvError>();
}

/// Prove every runtime-compilation failure can be inspected through the
/// one-dependency SDK without naming a component crate.
pub fn compile_error_terms(error: &CompileError) -> Vec<&OwnedTerm> {
    match error {
        CompileError::Eval { stage, source } => {
            let _: &'static str = stage;
            let _: &EvalError = source;
            Vec::new()
        }
        CompileError::Scan { reply }
        | CompileError::Parse { reply }
        | CompileError::Load { reply }
        | CompileError::Protocol { reply, .. } => vec![reply],
        CompileError::Compiler { errors, warnings } => vec![errors, warnings],
    }
}

/// Compile a module and compose its canonical identity into an MFA using only
/// the renamed public facade.
pub async fn compile_target(
    node: &Node,
    source: &str,
    timeout: std::time::Duration,
) -> Result<Mfa, CompileError> {
    let module: Atom = node.compile_and_load(source, timeout).await?;
    Ok(Mfa::new(module, atom("run"), 0))
}

/// Prove the blocking compiler returns the same composable identity.
pub fn compile_target_blocking(
    node: &Node,
    source: &str,
    timeout: std::time::Duration,
) -> Result<Mfa, CompileError> {
    let module: Atom = node.compile_and_load_blocking(source, timeout)?;
    Ok(Mfa::new(module, atom("run"), 0))
}

/// Prove the facade's node handle exposes ordinary Rust identity traits.
pub fn assert_node_identity_contract() {
    fn assert_identity<T: Clone + std::fmt::Debug + Eq + std::hash::Hash>() {}

    assert_identity::<Node>();
}

/// Read a VM's canonical public name through the one-dependency facade.
pub fn node_name(node: &Node) -> NodeName {
    node.name()
}

/// Prove an SDK-only consumer can inspect dynamic eval-name failures without
/// depending on `erly-symbols` directly.
pub fn invalid_eval_target(error: &EvalError) -> bool {
    matches!(
        error,
        EvalError::InvalidModuleName {
            source: AtomError::TooLong,
            ..
        } | EvalError::InvalidFunctionName {
            source: AtomError::TooLong,
            ..
        }
    )
}

/// Prove fiber eval uses the same SDK-visible atom error contract.
pub fn invalid_fiber_eval_target(error: &FiberEvalError) -> bool {
    matches!(
        error,
        FiberEvalError::InvalidModuleName {
            source: AtomError::TooLong,
            ..
        } | FiberEvalError::InvalidFunctionName {
            source: AtomError::TooLong,
            ..
        }
    )
}

/// Prove unexpected BEAM values remain available through the SDK facade.
pub fn invalid_eval_reply(error: &EvalError) -> Option<&OwnedTerm> {
    match error {
        EvalError::InvalidReply(reply) => Some(reply),
        _ => None,
    }
}

/// Borrow an invalid dynamic call reply for caller-side inspection.
pub fn invalid_call_reply(error: &CallError) -> Option<&OwnedTerm> {
    match error {
        CallError::InvalidReply(reply) => Some(reply),
        _ => None,
    }
}

/// Borrow an invalid generated-import reply for caller-side inspection.
pub fn invalid_import_reply(error: &ImportError) -> Option<&OwnedTerm> {
    match error {
        ImportError::InvalidReply(reply) => Some(reply),
        _ => None,
    }
}

/// Keep the generated import's public failure vocabulary explicit and
/// exhaustive in a one-dependency consumer.
pub fn classify_import_error(error: &ImportError) -> &'static str {
    match error {
        ImportError::Undef { .. } => "undef",
        ImportError::Raised(_) => "raised",
        ImportError::Timeout => "timeout",
        ImportError::Unavailable => "unavailable",
        ImportError::EncodingUnavailable => "encoding_unavailable",
        ImportError::Decode { .. } => "decode",
        ImportError::DecodeRejected { .. } => "decode_rejected",
        ImportError::Dispatch { .. } => "dispatch",
        ImportError::VmStopped => "vm_stopped",
        ImportError::InvalidReply(_) => "invalid_reply",
    }
}

/// Borrow the module and non-pid value returned by a registry resolver.
pub fn non_pid_resolver_reply(error: &ResolveError) -> Option<(&Atom, &OwnedTerm)> {
    match error {
        ResolveError::NotPid { module, returned } => Some((module, returned)),
        _ => None,
    }
}

/// Every resolver failure retains a canonical registry identity through the
/// one-dependency facade.
pub fn resolver_module(error: &ResolveError) -> &Atom {
    match error {
        ResolveError::Eval { module, .. }
        | ResolveError::NotPid { module, .. }
        | ResolveError::ResultUnavailable { module, .. }
        | ResolveError::ResultRetirementIncident { module } => module,
    }
}

/// Prove boot validation exposes a typed, inspectable target collection.
pub fn missing_native_imports(error: &BootError) -> Option<&NativeImportTargets> {
    match error {
        BootError::Beam(source) => source.missing_native_imports(),
        _ => None,
    }
}

/// Borrow the first missing native import reported during boot validation.
pub fn first_missing_native_import(error: &BootError) -> Option<&Mfa> {
    missing_native_imports(error)?.iter().next()
}

/// Prove an embedded application's BEAM failure remains an inspectable term.
pub fn application_boot_reason(error: &BootError) -> Option<&OwnedTerm> {
    let source = match error {
        BootError::Beam(source) => source.as_application_boot_source()?,
        _ => return None,
    };
    match source {
        BootExecError::ApplyFailed { reason, .. } | BootExecError::KernelProcess { reason, .. } => {
            Some(reason)
        }
        _ => None,
    }
}

/// Recover the typed kernel application metadata failure behind boot.
pub fn kernel_application_source(error: &BootError) -> Option<&AppKeysLoadError> {
    match error {
        BootError::Beam(source) => source.as_kernel_application_source(),
        _ => None,
    }
}

/// Recover an invalid application name and its atom conversion failure.
pub fn invalid_application_name_source(error: &BootError) -> Option<(&str, &AtomError)> {
    match error {
        BootError::Beam(source) => Some((
            source.invalid_application_name()?,
            source.as_invalid_application_name_source()?,
        )),
        _ => None,
    }
}

/// Recover the scheduler infrastructure failure through the one-crate facade.
pub fn runtime_boot_source(error: &BootError) -> Option<&SchedulerRuntimeError> {
    match error {
        BootError::Runtime { source } => Some(source),
        _ => None,
    }
}

/// Inspect an async startup task failure without naming Tokio as a dependency.
pub fn boot_host_task_source(error: &BootError) -> Option<&(dyn std::error::Error + 'static)> {
    match error {
        BootError::HostTaskCancelled { source } | BootError::HostTaskPanicked { source } => {
            Some(source)
        }
        _ => None,
    }
}

/// Inspect an async shutdown task failure without naming Tokio as a dependency.
pub fn shutdown_task_source(error: &ShutdownError) -> &(dyn std::error::Error + 'static) {
    match error {
        ShutdownError::HostTaskCancelled { source }
        | ShutdownError::HostTaskPanicked { source } => source,
    }
}

/// The boot-script packaging failure stays reachable as a source chain; its
/// concrete type is deliberately not part of the facade (2026-07 contract
/// review, decision 2).
pub fn boot_script_source(error: &BootExecError) -> Option<&(dyn std::error::Error + 'static)> {
    match error {
        BootExecError::Script(source) => Some(source),
        _ => None,
    }
}

/// Prove a named-node boot failure is reachable by type from `Vm::start`'s
/// error without a caller-side downcast (2026-07 contract review, decision 1).
pub fn named_node_boot_source(error: &sdk::embed::BeamBootError) -> Option<&NamedNodeBootError> {
    error.as_named_node_source()
}

/// Prove the facade exposes the matchable embedded-shutdown outcome.
pub fn shutdown_completed(outcome: ShutdownOutcome) -> bool {
    matches!(outcome, ShutdownOutcome::Drained)
}

/// Prove an SDK-only consumer can distinguish every scheduler shutdown result.
pub fn shutdown_outcome_name(outcome: ShutdownOutcome) -> &'static str {
    match outcome {
        ShutdownOutcome::Drained => "drained",
        ShutdownOutcome::TimedOut => "timed_out",
        ShutdownOutcome::SchedulerStopped => "scheduler_stopped",
        ShutdownOutcome::SchedulerPanicked => "scheduler_panicked",
    }
}

/// Typed service state admitted through a service specification.
pub struct Counter {
    calls: u64,
}

impl TypedGenServer for Counter {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Counter {
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong, Self> {
        self.calls += 1;
        TypedCallReply::Reply(Pong {
            sequence: request.sequence,
        })
    }
}

#[cfg(test)]
struct PanickingTerminate;

#[cfg(test)]
impl TypedGenServer for PanickingTerminate {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, _: &mut SvcCtx<'_>) {
        panic!("typed terminate fixture");
    }
}

#[cfg(test)]
impl HandleCall<Ping> for PanickingTerminate {
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong, Self> {
        TypedCallReply::stop(
            Pong {
                sequence: request.sequence,
            },
            OwnedTerm::portable_atom(atom("normal")),
        )
    }
}

/// A typed callback can hand asynchronous work to the VM runtime without
/// exposing a raw gen_call call.
pub fn deferred_pong<S>(sequence: u64) -> TypedCallReply<Pong, S> {
    TypedCallReply::defer(async move { Pong { sequence } })
}

/// Timeout-bearing typed actions use Rust's standard duration type.
pub fn timed_pong<S>(sequence: u64, after: std::time::Duration) -> TypedCallReply<Pong, S> {
    TypedCallReply::ReplyTimeout {
        reply: Pong { sequence },
        after,
    }
}

/// Typed stop reasons stay owned and can cross callback boundaries unchanged.
pub fn stop_with_reason<S>(reason: OwnedTerm) -> TypedAction<S> {
    TypedAction::Stop { reason }
}

/// Construct the typed callback through the VM's current service admission.
pub fn counter_service() -> ServiceSpec {
    ServiceSpec::typed(|| Counter { calls: 0 })
}

/// ETF callback fixture admitted through its service specification.
pub struct RawPlanner;

impl GenServer for RawPlanner {
    type State = i64;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        match args {
            EtfTerm::SmallInteger(value) => Ok(i64::from(value)),
            EtfTerm::Integer(value) => Ok(i64::from(value)),
            other => Err(other),
        }
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        let EtfTerm::Tuple(elements) = &call.request else {
            return call.reply(EtfTerm::Atom(atom("bad_request")), state);
        };
        let [EtfTerm::Atom(tag), value] = elements.as_slice() else {
            return call.reply(EtfTerm::Atom(atom("bad_request")), state);
        };
        if tag.as_str() == "round_trip" {
            let value = value.clone();
            return call.reply(value, state);
        }
        if tag.as_str() != "raw_add" {
            return call.reply(EtfTerm::Atom(atom("bad_request")), state);
        }
        let value = match value {
            EtfTerm::SmallInteger(value) => i64::from(*value),
            EtfTerm::Integer(value) => i64::from(*value),
            _ => {
                return call.reply(EtfTerm::Atom(atom("bad_request")), state);
            }
        };
        let next = state + value;
        let Ok(reply) = i32::try_from(next) else {
            return call.reply(EtfTerm::Atom(atom("out_of_range")), state);
        };
        call.reply(EtfTerm::Integer(reply), next)
    }

    fn handle_cast(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

/// Construct the ETF callback with its existing initialization protocol.
pub fn planner_service(initial: i32) -> ServiceSpec {
    ServiceSpec::gen_server::<RawPlanner>(EtfTerm::Integer(initial))
}

/// Construct a VM-owned fiber using the current native terminal contract.
pub fn watcher_process() -> sdk::process::FiberProcessSpec {
    ProcessSpec::fiber(|_fiber| -> Result<(), sdk::process::SelectedNativeExitSource> { Ok(()) })
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use crate::{
        ByteShapes, Envelope, NestedNumbers, PanickingTerminate, Ping, Pong, RawAdd,
        index_node_destinations,
    };
    use sdk::codec::ConvError;
    use sdk::embed::{
        ApplicationBundle, BootError, EpmdOwnership, LocalClusterStartError, NamedNodeBootError,
        NodeCoordError, RuntimeArchiveError, RuntimeBundle, SchedulerRuntimeError, SpawnLimitError,
    };
    use sdk::imports::ImportError;
    use sdk::messaging::{Dest, NodeDownReason, NodeInfo};
    use sdk::prelude::*;
    use sdk::process::{
        AtomError, AtomInternError, AtomTableError, CallError, ErlPid, EvalError, FiberCallError,
        FiberEvalError, NodeDest, NodeDestError, ProcessEffectError, ResolveError, SpawnError,
    };

    struct TestWorkspace(PathBuf);

    impl TestWorkspace {
        fn new(label: &str) -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);

            loop {
                let path = std::env::temp_dir().join(format!(
                    "dreamvm-native-sdk-{label}-{}-{}",
                    std::process::id(),
                    NEXT_ID.fetch_add(1, Ordering::Relaxed)
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create external-consumer test workspace: {error}"),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_facade_is_reachable() {
        let _constructor = dreamvm_test::Vm::new;
        let _minimal: dreamvm_test::Vm = Default::default();
        fn assert_error<E: std::error::Error>() {}
        assert_error::<dreamvm_test::TestVmError>();
        let _structured_eval: Option<dreamvm_test::EvalError> = None;
    }

    fn codec_service(vm: &Vm) -> ProcessHandle {
        vm.node()
            .spawn_service_blocking(crate::planner_service(7))
            .expect("admit existing ETF codec fixture")
    }

    #[test]
    fn binary_wrappers_preserve_bytes_across_the_public_codec() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start codec owner");
        let service = codec_service(&vm);
        let source = vec![0, 1, 127, 128, 255];
        let value = ByteShapes {
            binary: Bytes::from(source.clone()),
            byte_list: source.clone(),
        };
        let result = crate::round_trip(&service, value.clone())
            .expect("actual binary/list codec transaction");
        assert_eq!(result, value);
        let manual: Pong = crate::decode_as(&service, crate::ManualPong(Pong { sequence: 42 }))
            .expect("manual encoder delegates the current recipe");
        assert_eq!(manual.sequence, 42);
        crate::field_bound_derive_contract(&service).expect("field-based generic codec bounds");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn list_size_and_open_arguments_use_actual_lexical_bifs() {
        let mut vm = dreamvm_test::Vm::with_otp().expect("pinned runtime dependencies");
        vm.load_erl(
            r#"
            -module('Elixir.NativeSdkConsumer.Nif').
            -export([list_size/1, byte_count/1, increment/1, echo/1]).
            list_size(_) -> erlang:nif_error(nif_not_loaded).
            byte_count(_) -> erlang:nif_error(nif_not_loaded).
            increment(_) -> erlang:nif_error(nif_not_loaded).
            echo(_) -> erlang:nif_error(nif_not_loaded).
        "#,
        )
        .expect("load genuine containing-module NIF stubs");
        vm.load_erl(
            r#"
            -module(native_sdk_lexical_probe).
            -export([run/0]).
            run() ->
                3 = 'Elixir.NativeSdkConsumer.Nif':list_size([1,2,3]),
                true = try 'Elixir.NativeSdkConsumer.Nif':list_size([1,nope]) of
                    _ -> false catch error:badarg -> true end,
                true = try 'Elixir.NativeSdkConsumer.Nif':list_size([1|2]) of
                    _ -> false catch error:badarg -> true end,
                4 = 'Elixir.NativeSdkConsumer.Nif':byte_count(<<1,2,3,4>>),
                42 = 'Elixir.NativeSdkConsumer.Nif':increment(41),
                true = try 'Elixir.NativeSdkConsumer.Nif':increment(18446744073709551615) of
                    _ -> false catch error:badarg -> true end,
                Value = {nested, #{binary => <<1,2>>, list => [1,{two,3}]}},
                Value = 'Elixir.NativeSdkConsumer.Nif':echo(Value),
                Value = native_sdk_consumer:detach_open_term(Value),
                true.
        "#,
        )
        .expect("compile and load the existing lexical consumer proof");
        let result = vm
            .call("native_sdk_lexical_probe", "run", &[])
            .expect("real BEAM calls lexical providers");
        assert_eq!(result.as_portable_atom().map(Atom::as_str), Some("true"));
    }

    #[test]
    fn byte_wrapper_maps_accept_borrowed_slice_keys() {
        let binaries = std::collections::HashMap::from([(Bytes::copy_from_slice(b"dream"), 1)]);
        assert_eq!(crate::lookup_binary(&binaries, b"dream"), Some(&1));
        assert_eq!(crate::lookup_binary(&binaries, b"awake"), None);
    }

    #[test]
    fn nested_protocol_decode_preserves_typed_refusal() {
        #[derive(Encode)]
        struct WrongNumbers {
            rows: Vec<std::collections::HashMap<String, Bytes>>,
        }
        let vm = Vm::start_blocking(VmConfig::new()).expect("start conversion owner");
        let service = codec_service(&vm);
        let value = WrongNumbers {
            rows: vec![std::collections::HashMap::from([(
                "count".to_owned(),
                Bytes::copy_from_slice(b"many"),
            )])],
        };
        let error = crate::decode_as::<_, NestedNumbers>(&service, value)
            .expect_err("binary is not integer");
        let CallError::Decode { error, .. } = error else {
            panic!("conversion failure must retain its typed source");
        };
        assert_eq!(error, ConvError::wrong_type("u64", "binary"));
        let result =
            crate::round_trip(&service, Envelope { value: 42_i64 }).expect("generic owned field");
        assert_eq!(result.value, 42);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn configured_test_vm_starts_a_persistent_runtime() {
        let configured = dreamvm_test::Vm::new();
        let vm = dreamvm_test::LiveVm::start(configured)
            .expect("configured test VM starts its persistent runtime");

        assert_eq!(vm.sink().as_str(), "dreamvm_test_sink");
        let initial = vm.try_receive::<i64>();
        assert!(matches!(initial, Ok(None)), "initial receive: {initial:?}");
        assert!(matches!(
            vm.receive::<i64>(Duration::ZERO),
            Err(dreamvm_test::TestVmError::ReceiveTimeout { timeout })
                if timeout == Duration::ZERO
        ));
        vm.kill(&vm.sink_pid())
            .expect("the running scheduler accepts process termination");
        // The exit signal is asynchronous; the sink endpoint closes once the
        // process has exited.
        let after_kill = vm.receive::<i64>(Duration::from_secs(2));
        assert!(
            matches!(after_kill, Err(dreamvm_test::TestVmError::SinkStopped)),
            "killing the sink closes its native bridge: {after_kill:?}"
        );
    }

    #[test]
    fn test_facade_accepts_explicit_elixir_toolchain_roots() {
        let workspace = TestWorkspace::new("explicit-roots");
        let workspace = workspace.path();
        let otp = workspace.join("otp");
        let elixir = workspace.join("elixir");
        std::fs::create_dir_all(otp.join("lib/kernel-0/ebin")).expect("create explicit OTP root");
        std::fs::create_dir_all(elixir.join("lib/elixir/ebin"))
            .expect("create explicit Elixir root");

        let vm = dreamvm_test::Vm::with_elixir_roots(&otp, &elixir)
            .expect("explicit roots form a test code path");
        let live = dreamvm_test::LiveVm::with_elixir_roots(&otp, &elixir)
            .expect("explicit roots start a persistent test VM");
        drop((vm, live));

        let missing = workspace.join("missing-elixir");
        let error = match dreamvm_test::Vm::with_elixir_roots(&otp, &missing) {
            Ok(_) => panic!("missing Elixir root must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            dreamvm_test::TestVmError::EmptyElixirRoot(root) if root == missing
        ));
    }

    #[test]
    fn test_facade_stubs_the_application_protocol_on_a_real_vm() {
        let vm = dreamvm_test::LiveVm::new();
        let server = dreamvm_test::stub_server::<Ping>(&vm, "ping_stub", |request| Pong {
            sequence: request.sequence + 1,
        })
        .expect("start typed protocol stub");

        let reply = server
            .call_blocking(Ping { sequence: 41 }, std::time::Duration::from_secs(2))
            .expect("call typed protocol stub");
        assert_eq!(reply.sequence, 42);
    }

    #[test]
    fn blocking_call_deadline_cancels_an_unanswered_alias() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");
        let silent = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::async_task(|mut ctx| async move {
                    while let Some(_delivery) = ctx.recv::<Ping>().await {}
                    Ok(())
                })
                .registered(Atom::known("silent_ping_server")),
            )
            .expect("start unanswered-call process");

        let started = std::time::Instant::now();
        let reply = silent.call_blocking(Ping { sequence: 41 }, Duration::from_millis(25));

        assert!(matches!(reply, Err(CallError::Timeout)));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the blocking caller must not wait past its deadline"
        );
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn local_node_name_is_available_through_the_renamed_facade() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");

        assert_eq!(crate::node_name(vm.node()).as_str(), "nonode@nohost");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn node_destinations_are_value_keys_through_the_renamed_facade() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");
        let process = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|_ctx| async { Ok(()) }))
            .expect("start external consumer process");

        let destinations = index_node_destinations(&process, Atom::known("destination_name"));
        assert_eq!(destinations.len(), 2);
        assert!(destinations.contains(&NodeDest::process(process)));
        assert!(destinations.contains(&NodeDest::local_name(Atom::known("destination_name"))));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn stop_reply_survives_a_panicking_terminate_callback() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| PanickingTerminate))
            .expect("start typed service through renamed facade");

        let reply = service
            .call_blocking(Ping { sequence: 42 }, Duration::from_secs(2))
            .expect("OTP stop-with-reply survives terminate panic");
        assert_eq!(reply.sequence, 42);

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn dynamic_atoms_enter_through_the_vm_owned_node() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");
        let atom = vm
            .node()
            .intern_atom("runtime_selected_name")
            .expect("intern dynamic atom");
        assert_eq!(atom.as_str(), "runtime_selected_name");

        let too_long = "a".repeat(256);
        assert!(matches!(
            vm.node().intern_atom(&too_long),
            Err(AtomInternError::Rejected {
                source: AtomTableError::NameTooLong { len: 256, max: 255 }
            })
        ));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn typed_import_reports_vm_shutdown_in_public_lifecycle_terms() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start external consumer VM");
        let node = vm.node().clone();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

        let error = crate::beam_length_blocking(&node, vec![1], Duration::from_secs(1))
            .expect_err("a stopped VM cannot run an import");
        assert!(matches!(error, ImportError::VmStopped));
        assert_eq!(crate::classify_import_error(&error), "vm_stopped");
        assert_eq!(
            crate::classify_import_error(&ImportError::EncodingUnavailable),
            "encoding_unavailable"
        );
    }

    #[test]
    fn renamed_facade_runs_an_etf_service_and_real_beam_native_info() {
        let scratch = TestWorkspace::new("raw-registration");
        let scratch = scratch.path();
        let ebin = scratch.join("native_sdk_fixture-0.0.0/ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture code path");
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../crates/dreamvm-test-fixtures/fixtures/native_spawn_contract.beam"),
            ebin.join("native_spawn_contract.beam"),
        )
        .expect("stage committed BEAM fixture");

        let vm = Vm::start_blocking(VmConfig::new().library_dir(&scratch))
            .expect("start external consumer VM");
        let planner = vm
            .node()
            .spawn_service_blocking(crate::planner_service(7).registered(atom("typed_planner")))
            .expect("admit ETF service through the current specification");
        assert_eq!(
            planner
                .call_blocking(RawAdd { value: 35 }, Duration::from_secs(2))
                .expect("raw service answers through its ETF callback"),
            42
        );
        let waiting = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                while let Some(_delivery) = ctx.recv::<Ping>().await {}
                Ok(())
            }))
            .expect("admit live native process for real BEAM inspection");
        let visible: bool = vm
            .node()
            .eval_blocking(
                "native_spawn_contract",
                "native_info_contract",
                &[waiting.pid().clone()],
                Duration::from_secs(2),
            )
            .expect("committed BEAM inspects the current native owner");
        assert!(visible);

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn public_errors_preserve_available_sources() {
        assert_eq!(
            crate::classify_spawn_error(&SpawnError::InitInterrupted),
            "init_interrupted"
        );
        assert_eq!(
            crate::classify_process_effect_error(&ProcessEffectError::VmStopped),
            "vm_stopped"
        );

        let value = || OwnedTerm::portable_small(42).expect("portable scalar");
        let invalid_eval = EvalError::InvalidReply(value());
        assert_eq!(
            crate::invalid_eval_reply(&invalid_eval).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
        let invalid_call = CallError::InvalidReply(value());
        assert_eq!(
            crate::invalid_call_reply(&invalid_call).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
        let invalid_import = ImportError::InvalidReply(value());
        assert_eq!(
            crate::invalid_import_reply(&invalid_import).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
        let not_pid = ResolveError::NotPid {
            module: atom("global"),
            returned: value(),
        };
        let (module, retained) =
            crate::non_pid_resolver_reply(&not_pid).expect("retained resolver reply");
        assert_eq!(module, &atom("global"));
        assert_eq!(retained.as_portable_small(), Some(42));
        assert_eq!(crate::resolver_module(&not_pid), &atom("global"));

        let runtime =
            RuntimeBundle::otp(b"not a ZIP".as_slice(), ApplicationBundle::empty()).unwrap_err();
        assert!(
            runtime
                .source()
                .is_some_and(|error| error.is::<RuntimeArchiveError>())
        );

        assert!(EvalError::VmStopped.source().is_none());

        let boot = BootError::Runtime {
            source: SchedulerRuntimeError::SchedulerBootStopped,
        };
        assert!(matches!(
            crate::runtime_boot_source(&boot),
            Some(SchedulerRuntimeError::SchedulerBootStopped)
        ));
        assert!(
            boot.source()
                .is_some_and(|error| error.is::<SchedulerRuntimeError>())
        );

        let invalid_name = FiberEvalError::InvalidFunctionName {
            name: "f".repeat(256),
            source: AtomError::TooLong,
        };
        assert!(
            invalid_name
                .source()
                .is_some_and(|error| error.is::<AtomError>())
        );

        let call = CallError::Destination(NodeDestError::ForeignProcessHandle {
            pid: ErlPid::new(Atom::known("foreign@host"), 1, 0, 0),
        });
        assert!(
            call.source()
                .is_some_and(|error| error.is::<NodeDestError>())
        );

        let decode = EvalError::Decode {
            source: value(),
            error: ConvError::wrong_type("integer", "float"),
        };
        assert!(decode.source().is_some_and(|error| error.is::<ConvError>()));

        let fiber_decode = FiberCallError::Decode {
            source: value(),
            error: ConvError::wrong_type("tuple", "integer"),
        };
        assert!(
            fiber_decode
                .source()
                .is_some_and(|error| error.is::<ConvError>())
        );

        let resolve = ResolveError::Eval {
            module: atom("global"),
            source: EvalError::Timeout,
        };
        assert_eq!(crate::resolver_module(&resolve), &atom("global"));
        assert!(
            resolve
                .source()
                .is_some_and(|error| error.is::<EvalError>())
        );

        let spawn = SpawnError::Other {
            source: Box::new(std::io::Error::other("child init failed")),
        };
        assert!(
            spawn
                .source()
                .is_some_and(|error| error.is::<std::io::Error>())
        );

        let conversion = ConvError::wrong_type("integer", "float");
        let test_decode = dreamvm_test::TestVmError::Decode(conversion.clone());
        assert!(
            test_decode
                .source()
                .is_some_and(|error| error.is::<ConvError>())
        );

        let oracle_parse = dreamvm_test::replay(
            &dreamvm_test::Vm::new(),
            "unused",
            "unused",
            concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        )
        .expect_err("a Cargo manifest is not an oracle file");
        assert!(
            oracle_parse
                .source()
                .is_some_and(|error| error.is::<dreamvm_test::OracleParseError>())
        );

        let import = ImportError::Decode {
            source: value(),
            error: conversion,
        };
        assert!(import.source().is_some_and(|error| error.is::<ConvError>()));

        let import_dispatch = ImportError::Dispatch {
            source: Box::new(std::io::Error::other("import dispatch failed")),
        };
        assert!(
            import_dispatch
                .source()
                .is_some_and(|error| error.is::<std::io::Error>())
        );
    }

    #[test]
    fn embedded_distribution_results_are_matchable_through_the_facade() {
        assert_eq!(
            crate::classify_epmd_ownership(EpmdOwnership::Embedded),
            "embedded"
        );
        assert_eq!(
            crate::classify_epmd_ownership(EpmdOwnership::External),
            "external"
        );

        let cluster_error = LocalClusterStartError::Connect {
            from: NodeName::parse("a@127.0.0.1").expect("valid node name"),
            to: NodeName::parse("b@127.0.0.1").expect("valid node name"),
            source: NodeCoordError::ConnectFailed {
                peer: NodeName::parse("b@127.0.0.1").expect("valid node name"),
                reason: "refused".to_owned(),
            },
        };
        let (from, to, source) = crate::local_cluster_connect_source(&cluster_error)
            .expect("connect source remains visible");
        assert_eq!((from, to), ("a@127.0.0.1", "b@127.0.0.1"));
        assert!(matches!(
            source,
            NodeCoordError::ConnectFailed { peer, reason }
                if peer.as_str() == "b@127.0.0.1" && reason == "refused"
        ));
        assert!(
            cluster_error
                .source()
                .is_some_and(|error| error.is::<NodeCoordError>())
        );

        let process_limit = NamedNodeBootError::ProcessLimit(SpawnLimitError);
        assert!(crate::named_node_process_limit(&process_limit).is_some());
        assert!(
            process_limit
                .source()
                .is_some_and(|error| error.is::<SpawnLimitError>())
        );
    }

    #[test]
    fn arbitrary_beam_values_share_one_owned_facade() {
        let value = || OwnedTerm::portable_small(42).expect("portable scalar");
        let global = Dest::global((atom("service"), 42_i64))
            .unwrap_or_else(|_| panic!("prepare global name"));
        assert!(crate::destination_has_open_name(&global));
        let via = NodeDest::via(atom("registry"), atom("service"));
        assert!(crate::node_destination_has_open_name(&via));
        let foreign = Delivery::<Ping>::Foreign(value());
        assert_eq!(
            crate::detached_delivery_value(&foreign).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
        let info = NodeInfo {
            reason: Some(NodeDownReason::Foreign(value())),
            ..NodeInfo::default()
        };
        assert_eq!(
            crate::unknown_node_down_reason(&info).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
        let down = FiberCallError::ServerDown(value());
        assert_eq!(
            crate::fiber_server_down_reason(&down).and_then(OwnedTerm::as_portable_small),
            Some(42)
        );
    }
}
