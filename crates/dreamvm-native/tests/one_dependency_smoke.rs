//! One-dependency proof for the Rust SDK.
//!
//! Two proofs:
//!
//! 1. `author_surface` names the ordinary application surface using only
//!    `dreamvm_native::prelude`. `raw_surface` separately proves the explicit
//!    scheduler-level namespace is complete.
//!
//! 2. `end_to_end` spawns typed, raw, and async services through `Node` and
//!    calls them with `Node::call_blocking`.
//!    The embedder's surface is now the persistent-Vm facade
//!    (`dreamvm_test::LiveVm`, the ONE dev-dependency) + the prelude's `Node`:
//!    no hand-rolled `Scheduler` bootstrap, no `$gen_call` term construction (the
//!    v0.8 C3 collapse).

#![cfg(feature = "beam")]

// ===========================================================================
// Proof 1: the author surface is nameable from the prelude alone.
// ===========================================================================
mod author_surface {
    #![allow(dead_code, unused_imports, type_alias_bounds)]

    // The ONE import. Everything below resolves through it.
    use dreamvm_native::prelude::*;

    // --- codec: derives + traits + the container/scalar types. ---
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

    // --- env: the call context + the suspend poles. ---
    type NamesEnv<'e, 'a, P, S> = Env<'e, 'a, P, S>;
    type NamesBifEnv<'e, 'a, P> = BifEnv<'e, 'a, P>;
    type NamesCanSuspend = CanSuspend;
    type NamesNoSuspend = NoSuspend;
    fn names_pole<S: Pole>() {}
    fn names_is_suspendable<S: IsSuspendable>() {}

    // --- typed services and native process homes. ---
    fn names_typed_gen_server<T: TypedGenServer>() {}
    fn names_typed_call_handler<R: Request, T: HandleCall<R>>() {}
    type NamesTypedCalls = calls![super::end_to_end::AddPair, super::end_to_end::ReadTotal];
    type NamesTypedCallReply<R> = TypedCallReply<R>;
    type NamesTypedAction = TypedAction;
    type NamesEtfTerm = EtfTerm;
    type NamesAtom = Atom;
    type NamesPid = Pid;

    // D1/D2: the async + thread process tiers (the bare, non-gen_server homes).
    type NamesProcessSpec<H> = ProcessSpec<H>;
    type NamesAsyncCtx = AsyncCtx;
    type NamesThreadCtx = ThreadCtx;
    type NamesRecvTimeout = RecvTimeout;
    type NamesExitReason = ExitReason;
    type NamesSpawnProcessError = SpawnProcessError;
    fn names_exit_reason_ext<R: ExitReasonExt>() {}

    // D3: the fiber (`sync`) tier -- the body handle + its deadline / timeout
    // types (the receive verbs are inherent methods on `Fiber`).
    type NamesFiber<'y> = Fiber<'y>;
    type NamesDeadline = Deadline;
    type NamesFiberRecvTimeout = FiberRecvTimeout;

    // --- resources: the handle + the owner-down hook. ---
    // The embedded VM gateway is available from the one-dependency facade.
    type NamesDream = Dream;
    type NamesDreamConfig = DreamConfig;
    type NamesBootError = BootError;
    type NamesApplicationBundle = ApplicationBundle;
    type NamesEmbeddedApplication = EmbeddedApplication;
    type NamesApplicationBundleError = ApplicationBundleError;
    type NamesRuntimeBundle = RuntimeBundle;
    type NamesRuntimeBundleError = RuntimeBundleError;
    type NamesRuntimeArchiveError = RuntimeArchiveError;
    type NamesRuntimeProfile = RuntimeProfile;

    // C6: the typed BEAM-config surface (the imports' config twin).
    type NamesAppEnvError = AppEnvError;
    fn names_app_env_host<H: AppEnvHost>() {}

    type NamesResource<T> = Resource<T>;
    fn names_on_owner_down<T: OnOwnerDown>() {}

    #[resource(name = "shared_counter")]
    struct SharedCounter(std::sync::atomic::AtomicU64);

    #[test]
    fn typed_resource_term_shares_its_rust_state() {
        let counter = Resource::new_nif(SharedCounter(std::sync::atomic::AtomicU64::new(1)));
        let term = OwnedTerm::encode(&counter);
        let decoded: Resource<SharedCounter> = term.decode().expect("typed resource");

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
    }

    // --- introspection: the typed BEAM-side reads (E3). The `Env` verbs
    //     (`registered` / `nodes` / `process_summary` / `memory`) are inherent
    //     methods on the already-named `Env`; here we name their typed results
    //     and their public read error. ---
    type NamesProcessSummary = ProcessSummary;
    type NamesMemoryStats = MemoryStats;
    type NamesIntrospectionError = IntrospectionError;
}

// Low-level host integration remains complete, but requires an explicit import
// instead of arriving through the ordinary author prelude.
mod raw_surface {
    #![allow(dead_code, unused_imports, type_alias_bounds)]

    use dreamvm_native::host::*;

    type NamesGenServerError<E> = GenServerError<E>;
    type NamesCallReply<S> = CallReply<S>;
    type NamesCastReply<S> = CastReply<S>;
    type NamesInfoReply<S> = InfoReply<S>;
    type NamesContinueReply<S> = ContinueReply<S>;
    type NamesSysReply<S> = SysReply<S>;
    type NamesTimeout = Timeout;
    type NamesTimeoutTimer = TimeoutTimer;
    type NamesTimerVerdict = TimerVerdict;
    type NamesSystemMessage = SystemMessage;
    type NamesGenCallEnvelope = GenCallEnvelope;
    type NamesScheduler = Scheduler;
    type NamesChildSpec = ChildSpec;
    type NamesRestartStrategy = RestartStrategy;
    type NamesRestartType = RestartType;
    type NamesShutdown = Shutdown;
    type NamesChildType = ChildType;
    type NamesModules = Modules;
    type NamesAutoShutdown = AutoShutdown;
    type NamesChildFactory = ChildFactory;
    type NamesChildSpawnError = ChildSpawnError;
    type NamesSupervisedChildSpec = SupervisedChildSpec;
    type NamesSupervisorSpec = SupervisorSpec;

    fn names_spawn_entry_points() {
        let _sup = spawn_supervisor;
        let _gs = spawn_gen_server::<super::end_to_end::Counter>;
        let _tgs = spawn_typed_gen_server::<super::end_to_end::TypedCounter>;
    }
}

// ===========================================================================
// Proof 2: define + spawn + call a gen_server, author code prelude-only.
// ===========================================================================
mod end_to_end {
    // Typed services use the ordinary prelude. The raw callback proof opts in
    // to the scheduler-level namespace explicitly.
    use dreamvm_native::host::*;
    use dreamvm_native::prelude::*;

    /// A counter service: `get` -> current value, `{add, N}` -> new value.
    /// Defined with nothing but `dreamvm_native::prelude`.
    pub struct Counter;

    impl GenServer for Counter {
        type State = i64;

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(0)
        }

        fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
            // Requests arrive as the codec tagged-tuple shapes the `Get` / `Add`
            // Request types encode to: `{get}` and `{add, N}`.
            match &envelope.request {
                EtfTerm::Tuple(els)
                    if els.len() == 1
                        && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "get") =>
                {
                    CallReply::Reply {
                        reply_term: EtfTerm::Integer(state as i32),
                        state,
                    }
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
                    CallReply::Reply {
                        reply_term: EtfTerm::Integer(next as i32),
                        state: next,
                    }
                }
                _ => CallReply::Reply {
                    reply_term: EtfTerm::Atom(Atom::from_utf8(b"bad_request").unwrap()),
                    state,
                },
            }
        }

        fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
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

        fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
            TypedAction::Continue
        }
    }

    impl HandleCall<AddPair> for TypedCounter {
        fn handle_call(&mut self, req: AddPair) -> TypedCallReply<i64> {
            let sum = req.a + req.b;
            self.total += sum;
            TypedCallReply::Reply(sum)
        }
    }

    impl HandleCall<ReadTotal> for TypedCounter {
        fn handle_call(&mut self, _req: ReadTotal) -> TypedCallReply<Total> {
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
        let async_task = ProcessSpec::async_task(atom("async_home"), |_ctx| async { Ok(()) });
        let thread = ProcessSpec::thread(atom("thread_home"), |_ctx| Ok(()));
        let fiber = ProcessSpec::fiber(atom("fiber_home"), |_fiber| Ok(())).stack_size(64 * 1024);

        let _ = node.spawn_process(async_task);
        let _ = node.spawn_process(thread);
        let _ = node.spawn_process(fiber);
    }

    // The embedder's surface, prelude + dreamvm-test only: boot a live VM, spawn
    // the prelude-defined gen_server through the `Node` handle, and CALL it -- no
    // hand-rolled `$gen_call` wire, no raw `Scheduler` drive. (`spawn_gen_server`
    // is also blocking, so this stays a synchronous `#[test]`: the async surface
    // is `Node::call` / `send`, exercised in `dreamvm-host-runtime`.)
    #[test]
    fn a_prelude_defined_gen_server_answers_a_real_gen_server_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();

        node.spawn_gen_server::<Counter>(atom("counter"), EtfTerm::Nil)
            .expect("spawn counter through the Node");

        // {add, 5} -> 5, {add, 7} -> 12, get -> 12: real call round trips, typed.
        assert_eq!(
            node.call_blocking(atom("counter"), Add { n: 5 })
                .expect("add 5"),
            5_i64
        );
        assert_eq!(
            node.call_blocking(atom("counter"), Add { n: 7 })
                .expect("add 7"),
            12_i64
        );
        assert_eq!(
            node.call_blocking(atom("counter"), Get {}).expect("get"),
            12_i64
        );
    }

    // The typed twin over the same surface. Its call set proves that two
    // Request types with different replies route through the prelude alone.
    #[test]
    fn a_prelude_defined_typed_gen_server_answers_a_real_gen_server_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();

        let counter = node
            .spawn_typed_gen_server(atom("typed_counter"), TypedCounter { total: 0 })
            .expect("spawn typed counter through the Node");

        assert_eq!(
            counter
                .call_blocking(AddPair { a: 20, b: 22 })
                .expect("add pair"),
            42_i64
        );
        assert_eq!(
            counter.call_blocking(ReadTotal).expect("read total"),
            Total { value: 42 }
        );
        let _: &Pid = counter.pid();
        let _: NodeDest = counter.into_node_dest();
    }

    #[test]
    fn concurrent_embedded_vms_keep_process_handles_and_shutdown_independent() {
        let dream_a = Dream::start(DreamConfig::new()).expect("boot VM A");
        let dream_b = Dream::start(DreamConfig::new()).expect("boot VM B");
        let counter_a = dream_a
            .node()
            .spawn_typed_gen_server(atom("counter"), TypedCounter { total: 0 })
            .expect("spawn counter A");
        let counter_b = dream_b
            .node()
            .spawn_typed_gen_server(atom("counter"), TypedCounter { total: 0 })
            .expect("spawn counter B");

        assert_eq!(
            counter_a.pid(),
            counter_b.pid(),
            "independent non-distributed VMs exercise colliding pid values"
        );
        assert_eq!(
            counter_a
                .call_blocking(AddPair { a: 20, b: 22 })
                .expect("call counter A"),
            42
        );
        assert_eq!(
            counter_b
                .call_blocking(AddPair { a: 1, b: 2 })
                .expect("call counter B"),
            3
        );

        let foreign: Result<i64, CallError> = dream_b
            .node()
            .call_blocking(&counter_a, AddPair { a: 100, b: 100 });
        assert!(matches!(
            foreign,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));
        assert_eq!(
            counter_b.call_blocking(ReadTotal).expect("read B"),
            Total { value: 3 },
            "rejecting A's handle must not dispatch to B's colliding pid"
        );

        assert_eq!(dream_a.stop(), ShutdownOutcome::Drained);
        assert_eq!(
            counter_b
                .call_blocking(AddPair { a: 4, b: 5 })
                .expect("B remains live after A stops"),
            9
        );

        let dream_c = Dream::start(DreamConfig::new()).expect("boot VM C after A stops");
        let counter_c = dream_c
            .node()
            .spawn_typed_gen_server(atom("counter"), TypedCounter { total: 0 })
            .expect("spawn counter C");
        assert_eq!(counter_a.pid(), counter_c.pid());

        let stale: Result<i64, CallError> = dream_c
            .node()
            .call_blocking(&counter_a, AddPair { a: 100, b: 100 });
        assert!(matches!(
            stale,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));
        assert_eq!(
            counter_c
                .call_blocking(ReadTotal)
                .expect("stale A handle leaves C untouched"),
            Total { value: 0 }
        );
        assert_eq!(
            counter_c
                .call_blocking(AddPair { a: 8, b: 13 })
                .expect("call counter C"),
            21
        );
        assert_eq!(
            counter_b.call_blocking(ReadTotal).expect("B still live"),
            Total { value: 12 }
        );

        assert_eq!(dream_c.stop(), ShutdownOutcome::Drained);
        assert_eq!(dream_b.stop(), ShutdownOutcome::Drained);
    }

    // The D1 async tier reached one-dependency-only: a `ProcessSpec::async_task`
    // process DEFINED with prelude imports (its body answers a `Delivery::Call`
    // via `reply_via`), SPAWNED through `Node::spawn_process`, and CALLED by its
    // registered name. Mirrors the TypedCounter proof for the bare-tier home.
    #[test]
    fn a_prelude_defined_async_tier_process_answers_a_call() {
        let vm = dreamvm_test::LiveVm::new();
        let node = vm.node().clone();
        let body_node = node.clone();

        let spec = ProcessSpec::async_task(atom("echo_adder"), move |mut ctx| async move {
            loop {
                match ctx.recv::<AddPair>().await {
                    None => return Ok(()),
                    Some(Delivery::Call { msg, from }) => {
                        let _ = from.reply_via(&body_node, msg.a + msg.b);
                    }
                    Some(_) => {}
                }
            }
        });
        node.spawn_process(spec)
            .expect("spawn echo_adder through the Node");

        assert_eq!(
            node.call_blocking(atom("echo_adder"), AddPair { a: 19, b: 23 })
                .expect("call the async-tier process"),
            42_i64
        );
    }
}
