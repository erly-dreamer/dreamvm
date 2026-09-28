//! One-dependency proof for the Rust SDK.
//!
//! Two proofs:
//!
//! 1. `author_surface` proves the legacy specialist surface. The selected
//!    public API is exercised by the typed and raw service calls below.
//!
//! 2. `end_to_end` spawns typed, raw, and async services through `Node` and
//!    calls them with `Node::call_blocking`.
//!    The test uses `dreamvm_test::LiveVm` plus the facade's `Node`, without
//!    reaching into scheduler setup or constructing `$gen_call` envelopes.

#![cfg(feature = "beam")]

// ===========================================================================
// Proof 1: the common path is prelude-only; specialist APIs use named modules.
// ===========================================================================
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod author_surface {
    #![allow(dead_code, unused_imports, type_alias_bounds)]

    // The common protocol, service, process, and VM lifecycle vocabulary.
    use dreamvm_native::bif::{decode_arg, encode_return};
    use dreamvm_native::codec::{
        BeamException, BigInt, ConvError, ExceptionClass, Inspect, IoData, TermBuilder,
    };
    use dreamvm_native::config::AppEnvError;
    use dreamvm_native::embed::{
        ApplicationBundle, ApplicationBundleError, BeamBootError, BeamBootStage, BootError,
        EmbeddedApplication, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError,
        RuntimeProfile,
    };
    use dreamvm_native::env::EnvOps;
    use dreamvm_native::introspection::{IntrospectionError, MemoryStats, ProcessSummary};
    use dreamvm_native::messaging::{Dest, DestError, IntoDest, ReplyError, ReplyTo};
    use dreamvm_native::prelude::*;
    use dreamvm_native::process::raw::{
        Call, CallReply, CastReply, ContinueReply, EtfTerm, GenServer, InfoReply, SysReply,
        SystemMessage, Timeout as RawTimeout,
    };
    use dreamvm_native::process::{
        AsyncCtx, Fiber, FiberRecvTimeout, FiberTimeout, RecvTimeout, SpawnError, ThreadCtx,
        TypedDeferredReply,
    };
    use dreamvm_native::resources::{
        OnOwnerDown, Resource, ResourceOwner, ResourceOwnerError, resource,
    };

    // --- codec: common derives plus explicitly imported specialist types. ---
    #[derive(Encode, Decode, PartialEq, Debug, Clone)]
    #[term(tuple)]
    struct Pong {
        seq: u32,
    }

    // An owned struct round-trips through Encode/Decode; `Bytes` is the
    // byte-buffer (binary) type, distinct from a `Vec<u8>` list.
    #[derive(Encode, Decode, PartialEq, Debug, Clone)]
    struct Payload {
        blob: Bytes,
        tags: Vec<u32>,
    }

    // A borrow-only struct exercises the zero-copy DecodeRef derive.
    #[derive(DecodeRef, PartialEq, Debug)]
    struct BorrowedView<'a> {
        raw: &'a [u8],
        label: &'a str,
    }

    type NamesBytes = Bytes;
    type NamesTermRef<'a> = TermRef<'a>;
    type NamesOwnedTerm = OwnedTerm;
    type NamesBeamException = BeamException;
    type NamesExceptionClass = ExceptionClass;
    type NamesTermBuilder = TermBuilder;
    type NamesConvError = ConvError;
    type NamesBigInt = BigInt;
    type NamesIoData = IoData;
    fn names_decode_ref<'a, T: DecodeRef<'a>>() {}

    // The Inspect derive and trait render typed state for sys:get_state/1.
    #[derive(Inspect)]
    struct Rendered {
        n: u32,
        #[inspect(redact)]
        secret: u32,
    }
    fn names_inspect<T: Inspect>() {}

    // --- messaging: the Request derive + reply assoc, the destination /
    //     delivery / reply-capability vocabulary. ---
    #[derive(Encode, Decode, Request, PartialEq, Debug, Clone)]
    #[term(tuple)]
    #[reply(Pong)]
    struct Ping {
        seq: u32,
    }

    type NamesDelivery<T> = Delivery<T>;
    type NamesDest = Dest;
    type NamesDestError = DestError;
    type NamesReplyTo = ReplyTo;
    type NamesReplyError = ReplyError;
    fn names_into_dest<T: IntoDest>() {}

    // --- env: the non-suspending BIF capability facade. ---
    fn names_env_ops(_: &mut dyn EnvOps) {}

    // --- typed services and native process homes. ---
    fn names_typed_gen_server<T: TypedGenServer>() {}
    fn names_typed_call_handler<R: Request, T: HandleCall<R>>() {}
    type NamesTypedCalls = calls![super::end_to_end::AddPair, super::end_to_end::ReadTotal];
    type NamesTypedCallReply<R> = TypedCallReply<R>;
    type NamesTypedDeferredReply<R> = TypedDeferredReply<R>;
    type NamesTypedAction = TypedAction;
    fn names_raw_gen_server<T: GenServer>() {}
    type NamesCallReply<S> = CallReply<S>;
    type NamesCastReply<S> = CastReply<S>;
    type NamesInfoReply<S> = InfoReply<S>;
    type NamesContinueReply<S> = ContinueReply<S>;
    type NamesSysReply<S> = SysReply<S>;
    type NamesSystemMessage = SystemMessage;
    type NamesRawTimeout = RawTimeout;
    type NamesCall = Call;
    type NamesEtfTerm = EtfTerm;
    type NamesAtom = Atom;
    type NamesPid = Pid;

    // The async-task and OS-thread process homes.
    type NamesProcessSpec<H> = ProcessSpec<H>;
    type NamesAsyncCtx = AsyncCtx;
    type NamesThreadCtx = ThreadCtx;
    type NamesRecvTimeout = RecvTimeout;
    type NamesExitReason = ExitReason;
    type NamesSpawnError = SpawnError;
    fn names_exit_reason_ext<R: ExitReasonExt>() {}

    // The scheduler-fiber process home. Receive operations are inherent methods
    // on `Fiber`; finite waits accept Duration and infinity uses FiberTimeout.
    type NamesFiber<'y> = Fiber<'y>;
    type NamesFiberTimeout = FiberTimeout;
    type NamesFiberRecvTimeout = FiberRecvTimeout;

    // --- resources and bundle assembly use their named modules. ---
    type NamesVm = Vm;
    type NamesVmConfig = VmConfig;
    type NamesAtomLimit = AtomLimit;
    type NamesBootError = BootError;
    type NamesBeamBootError = BeamBootError;
    type NamesBeamBootStage = BeamBootStage;
    type NamesApplicationBundle = ApplicationBundle;
    type NamesEmbeddedApplication = EmbeddedApplication;
    type NamesApplicationBundleError = ApplicationBundleError;
    type NamesRuntimeBundle = RuntimeBundle;
    type NamesRuntimeBundleError = RuntimeBundleError;
    type NamesRuntimeArchiveError = RuntimeArchiveError;
    type NamesRuntimeProfile = RuntimeProfile;

    // Typed BEAM application configuration.
    type NamesAppEnvError = AppEnvError;

    type NamesResource<T> = Resource<T>;
    type NamesResourceOwner = ResourceOwner;
    type NamesResourceOwnerError = ResourceOwnerError;
    fn names_on_owner_down<T: OnOwnerDown>() {}

    #[resource(name = "shared_counter")]
    struct SharedCounter(std::sync::atomic::AtomicU64);

    #[test]
    fn typed_resource_term_shares_its_rust_state() {
        let counter = Resource::new(SharedCounter(std::sync::atomic::AtomicU64::new(1)));
        let term = encode_return(counter.clone());
        let decoded: Resource<SharedCounter> = decode_arg(&term).expect("typed resource");

        decoded
            .with_value(|state| {
                state.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })
            .expect("open resource");
        assert_eq!(
            counter
                .with_value(|state| state.0.load(std::sync::atomic::Ordering::Relaxed))
                .expect("open resource"),
            2
        );

        decoded.close();
        assert!(decoded.is_closed());
        assert!(counter.is_closed());
    }

    // --- introspection: typed BEAM-side reads. The `Env` verbs
    //     (`registered` / `nodes` / `process_summary` / `memory`) are inherent
    //     methods on the already-named `Env`; here we name their typed results
    //     and their public read error. ---
    type NamesProcessSummary = ProcessSummary;
    type NamesMemoryStats = MemoryStats;
    type NamesIntrospectionError = IntrospectionError;
}

// ===========================================================================
// Proof 2: define + spawn + call a gen_server, author code prelude-only.
// ===========================================================================
mod end_to_end {
    // Typed callbacks use the prelude. The raw ETF callback opts into the
    // lower-level process vocabulary explicitly.
    use dreamvm_native::prelude::*;
    use dreamvm_native::process::raw::{
        Call, CallReply, CastReply, Context as Ctx, EtfTerm, GenServer, InfoReply,
    };
    use dreamvm_native::process::{CallError, IntoNodeDest, NodeDest, NodeDestError};

    const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

    /// A counter service: `get` -> current value, `{add, N}` -> new value.
    /// Defined with nothing but `dreamvm_native::prelude`.
    pub struct Counter;

    impl GenServer for Counter {
        type State = i64;

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(0)
        }

        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            // Requests arrive as the codec tagged-tuple shapes the `Get` / `Add`
            // Request types encode to: `{get}` and `{add, N}`.
            match &call.request {
                EtfTerm::Tuple(els)
                    if els.len() == 1
                        && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "get") =>
                {
                    call.reply(EtfTerm::Integer(state as i32), state)
                }
                EtfTerm::Tuple(els)
                    if els.len() == 2
                        && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "add") =>
                {
                    let n = match &els[1] {
                        EtfTerm::SmallInteger(v) => *v as i64,
                        EtfTerm::Integer(v) => *v as i64,
                        _ => 0,
                    };
                    let next = state + n;
                    call.reply(EtfTerm::Integer(next as i32), next)
                }
                _ => call.reply(
                    EtfTerm::Atom(Atom::from_utf8(b"bad_request").unwrap()),
                    state,
                ),
            }
        }

        fn handle_cast(
            state: Self::State,
            _msg: EtfTerm,
            _: &mut Ctx<'_>,
        ) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(
            state: Self::State,
            _msg: EtfTerm,
            _: &mut Ctx<'_>,
        ) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    /// `{add, N}` -- the codec tagged tuple the `Counter` matches; reply `i64`.
    #[derive(Encode, Decode, Request, Clone)]
    #[term(tuple)]
    #[reply(i64)]
    struct Add {
        n: i64,
    }

    /// One operation in the typed service's call set. Its reply is an integer.
    #[derive(Encode, Decode, Request, Clone)]
    #[term(tuple)]
    #[reply(i64)]
    pub struct AddPair {
        pub a: i64,
        pub b: i64,
    }

    /// A second operation with a different reply type.
    #[derive(Encode, Decode, Request, Clone)]
    #[term(tuple)]
    #[reply(Total)]
    pub struct ReadTotal;

    #[derive(Encode, Decode, PartialEq, Debug, Clone)]
    #[cfg_attr(feature = "term-heap-kernel-migration", term(tuple))]
    pub struct Total {
        pub value: i64,
    }

    pub struct TypedCounter {
        total: i64,
    }

    impl TypedGenServer for TypedCounter {
        type Calls = calls![AddPair, ReadTotal];
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    impl HandleCall<AddPair> for TypedCounter {
        fn handle_call(&mut self, req: AddPair, _: &mut ServiceContext<'_>) -> TypedCallReply<i64> {
            let sum = req.a + req.b;
            self.total += sum;
            TypedCallReply::Reply(sum)
        }
    }

    impl HandleCall<ReadTotal> for TypedCounter {
        fn handle_call(
            &mut self,
            _req: ReadTotal,
            _: &mut ServiceContext<'_>,
        ) -> TypedCallReply<Total> {
            TypedCallReply::Reply(Total { value: self.total })
        }
    }

    /// `{get}` -- the tag-only request; reply `i64`.
    #[derive(Encode, Decode, Request, Clone)]
    #[term(tuple)]
    #[reply(i64)]
    struct Get {}

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    /// Compile-only proof that every process home is constructible and
    /// spawnable through the public one-dependency prelude. Runtime behavior is
    /// exercised in `dreamvm-host-runtime`'s home-specific suites.
    #[allow(dead_code)]
    fn every_process_home_uses_spawn_process(node: &Node) {
        let async_task = ProcessSpec::async_task(|_ctx| async { Ok(()) });
        let thread = ProcessSpec::thread(|_ctx| Ok(()));
        let fiber = ProcessSpec::fiber(|_fiber| Ok(())).stack_size(64 * 1024);

        let _ = node.spawn_process_blocking(async_task);
        let _ = node.spawn_process_blocking(thread);
        let _ = node.spawn_process_blocking(fiber);
    }

    // The embedder's surface, prelude + dreamvm-test only: boot a live VM, spawn
    // the prelude-defined gen_server through a `ServiceSpec`, and CALL it -- no
    // hand-rolled `$gen_call` wire and no raw `Scheduler` drive.
    #[test]
    fn a_prelude_defined_gen_server_answers_a_real_gen_server_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();

        let counter = node
            .spawn_service_blocking(ServiceSpec::gen_server::<Counter>(EtfTerm::Nil))
            .expect("spawn counter through the Node");

        // {add, 5} -> 5, {add, 7} -> 12, get -> 12: real call round trips, typed.
        assert_eq!(
            counter
                .call_blocking(Add { n: 5 }, CALL_TIMEOUT)
                .expect("add 5"),
            5_i64
        );
        assert_eq!(
            counter
                .call_blocking(Add { n: 7 }, CALL_TIMEOUT)
                .expect("add 7"),
            12_i64
        );
        assert_eq!(
            counter.call_blocking(Get {}, CALL_TIMEOUT).expect("get"),
            12_i64
        );
    }

    // The one-shot typed-value shortcut remains useful when an already-built
    // anonymous value needs no policy. Reusable services use `ServiceSpec`.
    #[test]
    fn a_prelude_defined_typed_gen_server_answers_a_real_gen_server_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();

        let counter = node
            .spawn_typed_gen_server_blocking(TypedCounter { total: 0 })
            .expect("spawn typed counter through the Node");

        assert_eq!(
            counter
                .call_blocking(AddPair { a: 20, b: 22 }, CALL_TIMEOUT)
                .expect("add pair"),
            42_i64
        );
        assert_eq!(
            counter
                .call_blocking(ReadTotal, CALL_TIMEOUT)
                .expect("read total"),
            Total { value: 42 }
        );
        let _: &Pid = counter.pid();
        let _: NodeDest = counter.into_node_dest();
    }

    #[test]
    fn concurrent_embedded_vms_keep_process_handles_and_shutdown_independent() {
        let dream_a = Vm::start_blocking(VmConfig::new()).expect("boot VM A");
        let dream_b = Vm::start_blocking(VmConfig::new()).expect("boot VM B");
        let counter_a = dream_a
            .node()
            .spawn_service_blocking(
                ServiceSpec::typed(|| TypedCounter { total: 0 }).registered(atom("counter")),
            )
            .expect("spawn counter A");
        let counter_b = dream_b
            .node()
            .spawn_service_blocking(
                ServiceSpec::typed(|| TypedCounter { total: 0 }).registered(atom("counter")),
            )
            .expect("spawn counter B");

        assert_eq!(
            counter_a.pid(),
            counter_b.pid(),
            "independent non-distributed VMs exercise colliding pid values"
        );
        assert_eq!(
            counter_a
                .call_blocking(AddPair { a: 20, b: 22 }, CALL_TIMEOUT)
                .expect("call counter A"),
            42
        );
        assert_eq!(
            counter_b
                .call_blocking(AddPair { a: 1, b: 2 }, CALL_TIMEOUT)
                .expect("call counter B"),
            3
        );

        let foreign: Result<i64, CallError> =
            dream_b
                .node()
                .call_blocking(&counter_a, AddPair { a: 100, b: 100 }, CALL_TIMEOUT);
        assert!(matches!(
            foreign,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));
        assert_eq!(
            counter_b
                .call_blocking(ReadTotal, CALL_TIMEOUT)
                .expect("read B"),
            Total { value: 3 },
            "rejecting A's handle must not dispatch to B's colliding pid"
        );

        assert_eq!(dream_a.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(
            counter_b
                .call_blocking(AddPair { a: 4, b: 5 }, CALL_TIMEOUT)
                .expect("B remains live after A stops"),
            9
        );

        let dream_c = Vm::start_blocking(VmConfig::new()).expect("boot VM C after A stops");
        let counter_c = dream_c
            .node()
            .spawn_service_blocking(
                ServiceSpec::typed(|| TypedCounter { total: 0 }).registered(atom("counter")),
            )
            .expect("spawn counter C");
        assert_eq!(counter_a.pid(), counter_c.pid());

        let stale: Result<i64, CallError> =
            dream_c
                .node()
                .call_blocking(&counter_a, AddPair { a: 100, b: 100 }, CALL_TIMEOUT);
        assert!(matches!(
            stale,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));
        assert_eq!(
            counter_c
                .call_blocking(ReadTotal, CALL_TIMEOUT)
                .expect("stale A handle leaves C untouched"),
            Total { value: 0 }
        );
        assert_eq!(
            counter_c
                .call_blocking(AddPair { a: 8, b: 13 }, CALL_TIMEOUT)
                .expect("call counter C"),
            21
        );
        assert_eq!(
            counter_b
                .call_blocking(ReadTotal, CALL_TIMEOUT)
                .expect("B still live"),
            Total { value: 12 }
        );

        assert_eq!(dream_c.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(dream_b.stop_blocking(), ShutdownOutcome::Drained);
    }

    // A prelude-defined async process can answer a typed call through its
    // context and be addressed by its registered name.
    #[test]
    fn a_prelude_defined_async_tier_process_answers_a_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();
        let spec = ProcessSpec::async_task(move |mut ctx| async move {
            loop {
                match ctx.recv::<AddPair>().await {
                    None => return Ok(()),
                    Some(Delivery::Call { msg, from }) => {
                        let _ = ctx.reply(from, msg.a + msg.b);
                    }
                    Some(_) => {}
                }
            }
        })
        .registered(atom("echo_adder"));
        node.spawn_process_blocking(spec)
            .expect("spawn echo_adder through the Node");

        assert_eq!(
            node.call_blocking(atom("echo_adder"), AddPair { a: 19, b: 23 }, CALL_TIMEOUT,)
                .expect("call the async-tier process"),
            42_i64
        );
    }
}
