//! External compile and runtime proof for the one-dependency native SDK.

use sdk::process::ServiceContext as SvcCtx;

use sdk::process::raw::Context as Ctx;

use sdk::prelude::*;
use sdk::bif::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermIntegerSignMagnitude, CancelToken, Exception, ReprView, Term, bif};
use sdk::env::EnvOps;
use sdk::codec::{
    BeamException, ConvError, ConvErrorPathSegment, Inspect, IoData, TermBuilder, TermRef,
};
use sdk::config::{AppEnvError, AppEnvLookupError, app_env};
use sdk::embed::{
    AppKeysLoadError, ApplicationBundle, ApplicationBundleError, BeamEnvironment,
    BeamBootErrorNodeExt, BeamEnvironmentError, BootError, BootExecError,
    ChildCommandInstallError, ChildCommandPolicyError, EmbeddedApplication, EpmdOwnership,
    EpmdStartError, EpmdStrategy, LocalClusterConfig, LocalClusterStartError, NamedNodeBootError,
    NamedNodeConfig, NativeImportTargets, NodeCoordError, RuntimeArchiveError, RuntimeBundle,
    RuntimeBundleError, SchedulerRuntimeError, SchedulerTopology, SchedulerTopologyError,
    SpawnLimitError, VmConfigNodeExt,
};
use sdk::imports::{EnvImportHost, ImportError, beam_module};
use sdk::bif::register_nif_interception;
use sdk::introspection::{IntrospectionError, MemoryStats, ProcessSummary};
use sdk::messaging::{
    Dest, DestError, NodeDownReason, NodeInfo, ReplyError, ReplyScopeError, ReplyTo, Sig,
};
use sdk::process::{
    AsyncCtx, AtomError, AtomInternError, AtomTableError, CallError, Child, CompileError,
    DetachedReplyError, EvalError, Fiber, FiberCallError, FiberEvalError, FiberMultiCallOutcome,
    FiberRecvTimeout, FiberTimeout, FiberUnroutableDest, IntoNodeDest, Mfa, MfaParseError, MultiCallOutcome,
    ErlPid, NodeDest, NodeDestError, Port, ProcessEffectError,
    ProcessMonitor, RecvTimeout, Ref, RegisteredNameOwner, ResolveError, SendError, ServiceStart,
    Shutdown, SpawnError, SpecError, SupervisorChildStartError, SupervisorOperationError,
    SupervisorStartError, ThreadCtx, TryRecvError, WaitError, atom,
};
use sdk::process::raw::{
    Call, CallReply, CastReply, EffectError, EtfTerm, GenServer, InfoReply,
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
        CURRENT_PROCESS_BIF,
        LIST_SIZE_BIF,
        BYTE_COUNT_BIF,
        CONFIGURED_POOL_SIZE_BIF,
    ],
    load: already_loaded,
    verified: {
        min: "1.0.0",
        max: "1.0.0",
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
pub async fn exit_async(
    ctx: &mut AsyncCtx,
    target: Pid,
) -> Result<(), ProcessEffectError> {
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
        || async { Counter { calls: 0 } },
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
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => value,
        Ok(Ok(_)) => return call.raise(ExceptionSpec::BadArg).expect("one terminal"),
        _ => return call.raise(ExceptionSpec::RustPanic).expect("one terminal"),
    };
    let value = value + 1;
    call.return_built(args, &[], move |builder| {
        let value = builder.unsigned_integer(value)?;
        builder.select(value)
    }).expect("install exact unsigned result")
}

#[derive(Decode)]
struct NativeDiagnosticInput {
    items: Vec<u64>,
}

/// A nested typed argument used to prove the SDK's BEAM-visible EEP-54
/// conversion diagnostic through the real runtime.
#[bif(
    module = "native_sdk_diagnostics",
    name = "sum",
    arity = 1,
    cost = 1
)]
fn diagnostic_sum(input: NativeDiagnosticInput) -> u64 {
    input.items.into_iter().sum()
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "self",
    arity = 0,
    cost = 1,
    wants_env = true
)]
fn current_process(env: &mut dyn EnvOps) -> Term {
    Term::pid(env.self_pid().into())
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "list_size",
    arity = 1,
    cost = "len(arg1)",
    wants_env = true
)]
fn list_size(_env: &mut dyn EnvOps, values: U64ListLength<'_>) -> u64 {
    values.len
}

struct U64ListLength<'term> {
    len: u64,
    _term: std::marker::PhantomData<&'term Term>,
}

impl<'term> DecodeRef<'term> for U64ListLength<'term> {
    fn decode_ref(term: TermRef<'term>) -> Result<Self, ConvError> {
        let head = term.raw();
        let mut cursor = head;
        let mut len = 0_usize;

        loop {
            match cursor.view() {
                ReprView::Nil => {
                    return Ok(Self {
                        len: len as u64,
                        _term: std::marker::PhantomData,
                    });
                }
                ReprView::Cons(item, tail) => {
                    u64::decode(TermRef::new(item))
                        .map_err(|error| error.at_index(len))?;
                    len += 1;
                    cursor = tail;
                }
                _ => {
                    return Err(if std::ptr::eq(cursor, head) {
                        ConvError::wrong_type("list", term)
                    } else {
                        ConvError::improper_list(TermRef::new(cursor)).at_index(len)
                    });
                }
            }
        }
    }
}

/// `env` is the single facade home of the BIF call context; the fully
/// qualified path proves it resolves without a second `bif` alias.
pub fn current_process_from_named_env(env: &mut dyn sdk::env::EnvOps) -> Pid {
    env.self_pid()
}

/// A BIF body uses the executing VM's quota for names selected at runtime.
pub fn dynamic_atom_from_env(
    env: &mut dyn sdk::env::EnvOps,
    name: &str,
) -> Result<Term, Exception> {
    env.intern_atom(name)
}

#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "byte_count",
    arity = 1,
    cost = 10,
    schedule = "dirty_cpu"
)]
fn byte_count(bytes: Bytes, cancel: CancelToken) -> Term {
    if cancel.is_cancelled() {
        Term::atom(Atom::known("cancelled"))
    } else {
        Term::int(bytes.as_slice().len() as i64)
    }
}

/// Dirty functions keep typed returns through the renamed one-dependency
/// facade; only the arguments need to be owned before the worker handoff.
#[bif(
    module = "native_sdk_typed_dirty",
    name = "byte_count",
    arity = 1,
    cost = 10,
    schedule = "dirty_cpu"
)]
fn typed_dirty_byte_count(bytes: Bytes, _cancel: CancelToken) -> u64 {
    bytes.len() as u64
}

/// Byte-list protocols use their own explicit facade type at a typed boundary;
/// the owned binary contract remains `Bytes`.
#[bif(
    module = "native_sdk_byte_list_contract",
    name = "reverse",
    arity = 1,
    cost = 1
)]
fn reverse_byte_list(value: ByteList) -> ByteList {
    let mut value = value.into_vec();
    value.reverse();
    value.into()
}

/// Configure an application archive using only the one-dependency SDK facade.
/// The bytes are the canonical archive emitted by DREAM's assembly tooling.
pub fn configure_application_bundle(
    otp_bytes: &'static [u8],
    application_bytes: &'static [u8],
    dependency_bytes: &'static [u8],
) -> Result<VmConfig, Box<dyn std::error::Error>> {
    let application =
        EmbeddedApplication::from_zip_bytes("consumer", "1.0.0", application_bytes)?;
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
        VmConfig::new()
            .runtime_bundle(RuntimeBundle::otp(otp, ApplicationBundle::empty())?),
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
pub fn local_cluster_epmd_source(
    error: &LocalClusterStartError,
) -> Option<&EpmdStartError> {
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
#[derive(Clone, Debug, Decode, Encode, Inspect)]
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
    fn encode(&self, builder: &mut TermBuilder) {
        self.0.encode(builder);
    }
}

/// Round-trip a typed reply through detached SDK term storage.
pub fn own_protocol_term(value: &Pong) -> Result<Pong, ConvError> {
    OwnedTerm::encode(value).decode()
}

/// Detached terms use their exact BEAM equality as ordinary Rust hash keys.
pub fn unique_terms(
    values: impl IntoIterator<Item = OwnedTerm>,
) -> std::collections::HashSet<OwnedTerm> {
    values.into_iter().collect()
}

/// Borrowed terms retain exact BEAM identity without detaching their storage.
pub fn unique_borrowed_terms<'a>(
    values: impl IntoIterator<Item = TermRef<'a>>,
) -> std::collections::HashSet<TermRef<'a>> {
    values.into_iter().collect()
}

/// Compare borrowed terms using exact Rust ordering and BEAM arithmetic order.
pub fn compare_borrowed_terms(
    left: TermRef<'_>,
    right: TermRef<'_>,
) -> (bool, std::cmp::Ordering, std::cmp::Ordering) {
    (left == right, left.cmp(&right), left.cmp_arith(&right))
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

/// A reply capability parsed from a raw gen-call envelope inside a BIF uses
/// the explicitly Env-only path. Process-home deliveries instead reply through
/// their context or a detached `Node` handle.
pub fn reply_from_bif_env(
    env: &mut dyn EnvOps,
    from: ReplyTo,
    value: Pong,
) -> Result<(), ReplyError> {
    from.reply_in_env(env, value)
}

/// Borrowed text field decoded without allocating an owned string.
#[derive(Debug, DecodeRef)]
pub struct BorrowedLabel<'a> {
    /// Label borrowed from the source binary.
    pub label: &'a str,
}

/// An open term may remain borrowed inside a derived facade-only view.
#[derive(Debug, DecodeRef)]
pub struct BorrowedOpenEnvelope<'a> {
    /// An application-defined field whose BEAM shape remains open.
    pub value: TermRef<'a>,
}

/// Decode an envelope while keeping its open field borrowed from `term`.
pub fn borrow_open_envelope<'a>(term: TermRef<'a>) -> Result<TermRef<'a>, ConvError> {
    Ok(BorrowedOpenEnvelope::decode_ref(term)?.value)
}

#[bif(module = "native_sdk_consumer", name = "detach_open_term", arity = 1, cost = 1)]
fn detach_open_term(term: sdk::codec::TermRef<'_>) -> OwnedTerm {
    term.to_owned()
}

/// A borrowed protocol derived entirely through the renamed SDK facade.
pub mod borrowed_codec {
    /// A zero-copy view over a tagged `{borrowed_header, Payload}` tuple.
    #[derive(Debug, sdk::codec::DecodeRef)]
    #[term(tuple, tag = "borrowed_header")]
    pub struct Header<'a> {
        /// Binary payload borrowed from the input term.
        pub payload: &'a [u8],
    }
}

static BORROWED_HEADER_PAYLOAD: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[bif(module = "native_sdk_consumer", name = "borrowed_header_size", arity = 1, cost = 1)]
fn borrowed_header_size(header: borrowed_codec::Header<'_>) -> u64 {
    BORROWED_HEADER_PAYLOAD.store(
        header.payload.as_ptr() as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    header.payload.len() as u64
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
    fn encode(&self, builder: &mut TermBuilder) {
        ().encode(builder);
    }
}

impl<T> Decode for WireMarker<T> {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        <()>::decode(term).map(|()| Self(std::marker::PhantomData))
    }
}

impl<'a, T> DecodeRef<'a> for WireMarker<T> {
    fn decode_ref(term: TermRef<'a>) -> Result<Self, ConvError> {
        <()>::decode_ref(term).map(|()| Self(std::marker::PhantomData))
    }
}

/// Marker proving generic derives do not require unused codec bounds.
pub struct MarkerWithoutCodec;

/// Envelope whose wire field supplies the only required codec bound.
#[derive(Decode, DecodeRef, Encode)]
pub struct FieldBoundEnvelope<T> {
    /// Marker wrapper with an unconditional wire contract.
    pub marker: WireMarker<T>,
}

/// Prove facade derives bind the field's contract instead of leaking a bound
/// onto every generic parameter.
pub fn field_bound_derive_contract() -> Result<(), ConvError> {
    let term = OwnedTerm::encode_owned(FieldBoundEnvelope::<MarkerWithoutCodec> {
        marker: WireMarker(std::marker::PhantomData),
    });
    let _: FieldBoundEnvelope<MarkerWithoutCodec> = term.decode()?;
    let _: FieldBoundEnvelope<MarkerWithoutCodec> = term.borrow().decode_ref()?;
    Ok(())
}

/// Nested numeric rows used to verify structured conversion paths.
#[derive(Debug, Decode)]
pub struct NestedNumbers {
    /// Rows whose map values must decode as unsigned integers.
    pub rows: Vec<std::collections::HashMap<String, u64>>,
}

/// Match a structured conversion path without parsing its display string.
pub fn is_first_row_value(path: &[ConvErrorPathSegment]) -> bool {
    matches!(
        path,
        [
            ConvErrorPathSegment::Field("rows"),
            ConvErrorPathSegment::Index(0),
            ConvErrorPathSegment::MapValue,
        ]
    )
}

/// A borrowed view may expose fields with distinct output lifetimes.
#[derive(Debug, DecodeRef)]
pub struct BorrowedPair<'left, 'right> {
    /// Text borrowed with the left output lifetime.
    pub left: &'left str,
    /// Bytes borrowed with the right output lifetime.
    pub right: &'right [u8],
}

/// Byte lists require an acknowledgement so they cannot be mistaken for
/// binaries in a derived mixed-language protocol.
#[derive(Debug, PartialEq, Decode, Encode)]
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

/// Owned binaries and decoded iodata expose byte views without exposing their
/// storage representation.
pub fn binary_wrapper_contract(
    source: Vec<u8>,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>), ConvError> {
    let binary = Bytes::from(source);
    let borrowed = binary.as_ref().to_vec();
    let term = OwnedTerm::encode_owned(binary);
    let binary_round_trip: Bytes = term.decode()?;
    let iodata: IoData = term.decode()?;
    let iodata_view = iodata.as_ref().to_vec();
    let normalized_binary = iodata.into_bytes();
    Ok((
        borrowed,
        binary_round_trip.into_vec(),
        iodata_view,
        normalized_binary.into_vec(),
    ))
}

/// Byte wrapper maps accept borrowed slices without allocating lookup keys.
pub fn lookup_byte_wrappers<'a>(
    binaries: &'a std::collections::HashMap<Bytes, u64>,
    byte_lists: &'a std::collections::HashMap<ByteList, u64>,
    iodata: &'a std::collections::HashMap<IoData, u64>,
    key: &[u8],
) -> [Option<&'a u64>; 3] {
    [binaries.get(key), byte_lists.get(key), iodata.get(key)]
}

/// Typed imports from the BEAM `erlang` module.
#[beam_module("erlang")]
pub mod beam {
    /// Return the length of a proper list.
    #[import]
    pub fn length(value: Vec<u64>) -> u64;

    /// Return the absolute value of an integer through inline dispatch.
    #[import(inline)]
    pub fn abs(value: i64) -> i64;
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

/// Run an explicitly inline import from a native BIF context.
pub fn inline_abs(env: &mut dyn EnvOps, value: i64) -> Result<i64, ImportError> {
    beam::abs(&EnvImportHost::new(env), value)
}

/// Typed application environment readers for the fixture application.
#[app_env("native_sdk_consumer")]
pub mod config {
    /// Read the configured worker pool size.
    #[env]
    pub fn pool_size() -> u64;
}

/// Read typed application configuration from an ordinary native BIF context.
#[bif(
    module = "Elixir.NativeSdkConsumer.Nif",
    name = "configured_pool_size",
    arity = 0,
    cost = 1,
    wants_env = true
)]
fn configured_pool_size(env: &mut dyn EnvOps) -> Result<u64, Exception> {
    config::pool_size(env).map_err(|error| match error {
        AppEnvError::Undefined { .. } => {
            Exception::error(Term::atom(Atom::known("undefined")))
        }
        AppEnvError::Decode { .. } => {
            Exception::error(Term::atom(Atom::known("bad_config")))
        }
        AppEnvError::Lookup { .. } => {
            Exception::error(Term::atom(Atom::known("config_unavailable")))
        }
    })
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
    process.send(message).await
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

/// Borrow the open name carried by a global or via destination.
pub fn destination_name(destination: &Dest) -> Option<&OwnedTerm> {
    match destination {
        Dest::Global(name) | Dest::Via(_, name) => Some(name),
        _ => None,
    }
}

/// Borrow the open name carried by a node-level global or via destination.
pub fn node_destination_name(destination: &NodeDest) -> Option<&OwnedTerm> {
    destination
        .as_global()
        .or_else(|| destination.as_via().map(|(_, name)| name))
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

    assert_error::<AppEnvError>();
    assert_error::<AppEnvLookupError>();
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
    assert_error::<DestError>();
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
        ImportError::InlineSuspended { .. } => "inline_suspended",
        ImportError::Timeout => "timeout",
        ImportError::Unavailable => "unavailable",
        ImportError::EncodingUnavailable => "encoding_unavailable",
        ImportError::Decode(_) => "decode",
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
        ResolveError::Eval { module, .. } | ResolveError::NotPid { module, .. } => module,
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
        BootExecError::ApplyFailed { reason, .. }
        | BootExecError::KernelProcess { reason, .. } => Some(reason),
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
pub fn boot_host_task_source(
    error: &BootError,
) -> Option<&(dyn std::error::Error + 'static)> {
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
pub fn named_node_boot_source(
    error: &sdk::embed::BeamBootError,
) -> Option<&NamedNodeBootError> {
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
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong> {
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
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong> {
        TypedCallReply::stop(
            Pong {
                sequence: request.sequence,
            },
            atom("normal"),
        )
    }
}

/// A typed callback can hand asynchronous work to the VM runtime without
/// exposing a raw gen_call call.
pub fn deferred_pong(sequence: u64) -> TypedCallReply<Pong> {
    TypedCallReply::defer(async move { Pong { sequence } })
}

/// Timeout-bearing typed actions use Rust's standard duration type.
pub fn timed_pong(sequence: u64, after: std::time::Duration) -> TypedCallReply<Pong> {
    TypedCallReply::ReplyTimeout {
        reply: Pong { sequence },
        after,
    }
}

/// Typed stop reasons stay owned and can cross callback boundaries unchanged.
pub fn stop_with_reason(reason: OwnedTerm) -> TypedAction {
    TypedAction::Stop { reason }
}

/// Construct the typed callback through the VM's current service admission.
pub fn counter_service() -> ServiceSpec {
    ServiceSpec::typed(|| Counter { calls: 0 })
}

/// Raw callback fixture registered under the type name used by the committed
/// `native_spawn_contract` BEAM module.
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

    fn handle_cast(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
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
        binary_wrapper_contract, borrow_open_envelope, compare_borrowed_terms, diagnostic_sum_shim,
        index_node_destinations, is_first_row_value, lookup_byte_wrappers, unique_borrowed_terms,
        unique_terms,
    };
    use sdk::prelude::*;
    use sdk::bif::Term;
    use sdk::codec::{ConvError, IoData};
    use sdk::config::{AppEnvError, AppEnvLookupError};
    use sdk::embed::{
        ApplicationBundle, BootError, EpmdOwnership, LocalClusterStartError, NamedNodeBootError,
        NodeCoordError, RuntimeArchiveError, RuntimeBundle, SchedulerRuntimeError, SpawnLimitError,
    };
    use sdk::imports::ImportError;
    use sdk::messaging::{Dest, NodeDownReason, NodeInfo};
    use sdk::process::{
        AtomError, AtomInternError, AtomTableError, CallError, EvalError, FiberCallError,
        FiberEvalError, ErlPid, NodeDest, NodeDestError, ProcessEffectError, ResolveError,
        SpawnError,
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

    #[test]
    fn sdk_bif_decode_failure_carries_public_mfa_and_nested_argument_detail() {
        let invalid = Term::map_from_pairs(vec![(
            Term::atom(Atom::from_utf8(b"items").expect("items atom")),
            Term::cons(
                Term::int(1),
                Term::cons(
                    Term::atom(Atom::from_utf8(b"nope").expect("nope atom")),
                    Term::nil(),
                ),
            ),
        )]);
        let exception = diagnostic_sum_shim(std::slice::from_ref(&invalid))
            .into_sync_result()
            .expect_err("typed decode must fail before the body");

        let (module, function, arguments) = exception
            .synthetic_top_frame
            .as_deref()
            .expect("SDK-native conversion failure must name its public MFA");
        assert_eq!(
            module.as_atom().unwrap().atom().as_str(),
            "native_sdk_diagnostics"
        );
        assert_eq!(function.as_atom().unwrap().atom().as_str(), "sum");
        assert_eq!(
            arguments.as_cons().map(|(head, _)| head),
            Some(&invalid)
        );

        let cause = Term::map_from_pairs(vec![(
            Term::int(1),
            Term::binary(
                b"Rust type NativeDiagnosticInput: at items[1]: expected integer, got atom \"nope\""
                    .to_vec(),
            ),
        )]);
        let expected = Term::map_from_pairs(vec![
            (
                Term::atom(Atom::from_utf8(b"cause").expect("cause atom")),
                cause,
            ),
            (
                Term::atom(Atom::from_utf8(b"module").expect("module atom")),
                Term::atom(
                    Atom::from_utf8(b"dreamvm_native_errors").expect("formatter module atom"),
                ),
            ),
        ]);
        assert_eq!(exception.top_frame_error_info.as_deref(), Some(&expected));
    }

    #[test]
    fn erl_error_formats_sdk_native_nested_conversion_diagnostic() {
        let mut vm = dreamvm_test::Vm::with_otp().expect("pinned OTP code path");
        vm.load_erl(
            r#"
                -module(native_sdk_diagnostic_probe).
                -export([run/0]).

                run() ->
                    try native_sdk_diagnostics:sum(#{items => [1, nope]})
                    catch
                        Class:Reason:Stacktrace ->
                            unicode:characters_to_binary(
                                erl_error:format_exception(Class, Reason, Stacktrace)
                            )
                    end.
            "#,
        )
        .expect("compile and load real BEAM probe");

        let formatted = vm
            .call("native_sdk_diagnostic_probe", "run", &[])
            .expect("probe returns formatted exception");
        let formatted = String::from_utf8_lossy(
            formatted
                .as_binary()
                .expect("unicode:characters_to_binary returns binary"),
        );
        assert!(formatted.contains("native_sdk_diagnostics:sum/1"), "{formatted}");
        assert!(formatted.contains("*** argument 1:"), "{formatted}");
        assert!(formatted.contains("Rust type NativeDiagnosticInput"), "{formatted}");
        assert!(
            formatted.contains("at items[1]: expected integer, got atom \"nope\""),
            "{formatted}"
        );
    }

    #[test]
    fn binary_wrappers_preserve_bytes_across_the_public_codec() {
        let source = vec![0, 1, 127, 128, 255];
        let (borrowed, binary, iodata, normalized) =
            binary_wrapper_contract(source.clone()).expect("binary codec round-trip");

        assert_eq!(borrowed, source);
        assert_eq!(binary, source);
        assert_eq!(iodata, source);
        assert_eq!(normalized, source);

        let shapes = ByteShapes {
            binary: Bytes::from(source.clone()),
            byte_list: source.clone(),
        };
        let encoded = OwnedTerm::encode_owned(shapes);
        assert_eq!(
            encoded.decode::<ByteShapes>(),
            Ok(ByteShapes {
                binary: Bytes::from(source.clone()),
                byte_list: source,
            })
        );
    }

    #[test]
    fn byte_wrapper_maps_accept_borrowed_slice_keys() {
        let key = b"dream".to_vec();
        let iodata = OwnedTerm::encode_owned(ByteList::from(key.clone()))
            .decode::<IoData>()
            .expect("byte list is iodata");
        let binaries = std::collections::HashMap::from([(Bytes::from(key.clone()), 1)]);
        let byte_lists =
            std::collections::HashMap::from([(ByteList::from(key.clone()), 2)]);
        let iodata = std::collections::HashMap::from([(iodata, 3)]);

        assert_eq!(
            lookup_byte_wrappers(&binaries, &byte_lists, &iodata, b"dream"),
            [Some(&1), Some(&2), Some(&3)]
        );
        assert_eq!(
            lookup_byte_wrappers(&binaries, &byte_lists, &iodata, b"awake"),
            [None, None, None]
        );
    }

    #[test]
    fn list_size_validates_without_materializing_the_typed_list() {
        let values = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        let size = super::U64ListLength::decode_ref(TermRef::new(&values))
            .expect("typed list size");
        assert_eq!(size.len, 3);

        let invalid = Term::cons(
            Term::int(1),
            Term::cons(
                Term::atom(Atom::from_utf8(b"nope").expect("nope atom")),
                Term::nil(),
            ),
        );
        assert!(super::U64ListLength::decode_ref(TermRef::new(&invalid)).is_err());
    }

    #[test]
    fn open_term_views_compose_through_the_renamed_facade() {
        let encoded = OwnedTerm::encode_owned(Envelope { value: 42_i64 });
        let value = borrow_open_envelope(encoded.borrow()).expect("borrowed open field");

        assert_eq!(value.decode::<i64>(), Ok(42));
    }

    #[test]
    fn derived_borrowed_views_are_direct_sync_bif_arguments() {
        let input = Term::tuple(vec![
            Term::atom(Atom::known("borrowed_header")),
            Term::binary(vec![1, 2, 3, 4]),
        ]);
        let payload = input.as_tuple().expect("borrowed header tuple")[1]
            .as_binary()
            .expect("borrowed payload")
            .as_ptr() as usize;

        let size = super::borrowed_header_size_shim(std::slice::from_ref(&input))
            .into_sync_result()
            .expect("borrowed header BIF return");
        assert_eq!(size.as_int(), Some(4));
        assert_eq!(
            super::BORROWED_HEADER_PAYLOAD.load(std::sync::atomic::Ordering::Relaxed),
            payload
        );
    }

    #[test]
    fn detached_terms_are_hash_keys_and_decode_paths_are_matchable() {
        let integer = OwnedTerm::encode(&1_i64);
        let same_integer = OwnedTerm::encode(&1_i64);
        let float = OwnedTerm::encode(&1.0_f64);
        let unique = unique_terms([integer.clone(), same_integer, float.clone()]);
        assert_eq!(unique.len(), 2);
        assert!(unique.contains(&integer));
        assert!(unique.contains(&float));

        #[derive(Encode)]
        struct WrongNumbers {
            rows: Vec<std::collections::HashMap<String, Bytes>>,
        }

        let rows = vec![std::collections::HashMap::from([(
            "count".to_owned(),
            Bytes::copy_from_slice(b"many"),
        )])];
        let term = OwnedTerm::encode_owned(WrongNumbers { rows });
        let error = term
            .decode::<NestedNumbers>()
            .expect_err("binary is not an integer");
        assert_eq!(error.path(), Some("rows[0][value]"));
        assert!(is_first_row_value(error.path_segments()));
    }

    #[test]
    fn borrowed_terms_compare_and_deduplicate_without_detaching() {
        let terms = [
            OwnedTerm::encode(&1_i64),
            OwnedTerm::encode(&1_i64),
            OwnedTerm::encode(&1.0_f64),
        ];
        let unique = unique_borrowed_terms(terms.iter().map(OwnedTerm::borrow));

        assert_eq!(unique.len(), 2);
        assert!(unique.contains(&terms[0].borrow()));
        assert!(unique.contains(&terms[2].borrow()));
        assert_eq!(
            compare_borrowed_terms(terms[0].borrow(), terms[2].borrow()),
            (
                false,
                std::cmp::Ordering::Less,
                std::cmp::Ordering::Equal,
            )
        );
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
        vm.kill(vm.sink_pid())
            .expect("the running scheduler accepts process termination");
        vm.drain();
        let after_drain = vm.try_receive::<i64>();
        assert!(
            matches!(after_drain, Err(dreamvm_test::TestVmError::SinkStopped)),
            "killing the sink closes its native bridge: {after_drain:?}"
        );
    }

    #[test]
    fn test_facade_accepts_explicit_elixir_toolchain_roots() {
        let workspace = TestWorkspace::new("explicit-roots");
        let workspace = workspace.path();
        let otp = workspace.join("otp");
        let elixir = workspace.join("elixir");
        std::fs::create_dir_all(otp.join("lib/kernel-0/ebin"))
            .expect("create explicit OTP root");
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
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                    while let Some(_delivery) = ctx.recv::<Ping>().await {}
                    Ok(())
                },
            ).registered(Atom::known("silent_ping_server")))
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
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
                "../../../crates/dreamvm-test-fixtures/fixtures/native_spawn_contract.beam",
            ),
            ebin.join("native_spawn_contract.beam"),
        )
        .expect("stage committed BEAM fixture");

        let vm = Vm::start_blocking(VmConfig::new().library_dir(&scratch))
            .expect("start external consumer VM");
        let planner = vm.node()
            .spawn_service_blocking(crate::planner_service(7).registered(atom("typed_planner")))
            .expect("admit ETF service through the current specification");
        assert_eq!(planner.call_blocking(RawAdd { value: 35 }, Duration::from_secs(2))
            .expect("raw service answers through its ETF callback"), 42);
        let waiting = vm.node().spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            while let Some(_delivery) = ctx.recv::<Ping>().await {}
            Ok(())
        })).expect("admit live native process for real BEAM inspection");
        let visible: bool = vm.node().eval_blocking(
            "native_spawn_contract", "native_info_contract", &[waiting.pid().clone()],
            Duration::from_secs(2),
        ).expect("committed BEAM inspects the current native owner");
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

        let unexpected = OwnedTerm::encode(&(Atom::known("unexpected"), 42_i64));
        let invalid_eval = EvalError::InvalidReply(unexpected.clone());
        assert_eq!(crate::invalid_eval_reply(&invalid_eval), Some(&unexpected));

        let invalid_call = CallError::InvalidReply(unexpected.clone());
        assert_eq!(crate::invalid_call_reply(&invalid_call), Some(&unexpected));

        let invalid_import = ImportError::InvalidReply(unexpected.clone());
        assert_eq!(
            crate::invalid_import_reply(&invalid_import),
            Some(&unexpected)
        );

        let not_pid = ResolveError::NotPid {
            module: atom("global"),
            returned: unexpected.clone(),
        };
        assert_eq!(
            crate::non_pid_resolver_reply(&not_pid),
            Some((&atom("global"), &unexpected))
        );
        assert_eq!(crate::resolver_module(&not_pid), &atom("global"));

        let runtime = RuntimeBundle::otp(
            b"not a ZIP".as_slice(),
            ApplicationBundle::empty(),
        )
        .unwrap_err();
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

        let float = Term::float(1.0);
        let decode = EvalError::Decode(ConvError::wrong_type(
            "integer",
            TermRef::new(&float),
        ));
        assert!(decode.source().is_some_and(|error| error.is::<ConvError>()));

        let integer = Term::int(1);
        let fiber_decode = FiberCallError::Decode(ConvError::wrong_type(
            "tuple",
            TermRef::new(&integer),
        ));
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

        let conversion = ConvError::wrong_type("integer", TermRef::new(&float));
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

        let import = ImportError::Decode(conversion);
        assert!(import.source().is_some_and(|error| error.is::<ConvError>()));

        let app_env = AppEnvError::Decode {
            app: "native_sdk_consumer",
            key: "pool_size",
            source: ConvError::wrong_type("integer", TermRef::new(&float)),
        };
        assert!(
            app_env
                .source()
                .is_some_and(|error| error.is::<ConvError>())
        );
        assert!(app_env.to_string().contains("native_sdk_consumer.pool_size"));

        let app_env_lookup = AppEnvError::Lookup {
            app: "native_sdk_consumer",
            key: "pool_size",
            source: AppEnvLookupError::new(std::io::Error::other("ac_tab unavailable")),
        };
        assert!(
            app_env_lookup
                .source()
                .is_some_and(|error| error.is::<AppEnvLookupError>())
        );
        assert!(app_env_lookup.to_string().contains("ac_tab unavailable"));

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
        let value = (Atom::known("service"), 42_i64);
        let expected = OwnedTerm::encode(&value);

        let global = Dest::global(value.clone());
        assert_eq!(crate::destination_name(&global), Some(&expected));

        let via = NodeDest::via(Atom::known("registry"), value.clone());
        assert_eq!(crate::node_destination_name(&via), Some(&expected));

        let foreign = Delivery::<Ping>::Foreign(expected.clone());
        assert_eq!(crate::detached_delivery_value(&foreign), Some(&expected));

        let info = NodeInfo {
            reason: Some(NodeDownReason::Foreign(expected.clone())),
            ..NodeInfo::default()
        };
        assert_eq!(crate::unknown_node_down_reason(&info), Some(&expected));

        let down = FiberCallError::ServerDown(expected.clone());
        assert_eq!(crate::fiber_server_down_reason(&down), Some(&expected));
        assert_eq!(expected.decode::<(Atom, i64)>(), Ok(value));
    }
}
