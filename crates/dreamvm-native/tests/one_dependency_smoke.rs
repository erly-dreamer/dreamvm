// Caller-created async bodies prove Send through the canonical Fragment and
// resident effect graph, matching the owning host-runtime compiler budget.
#![recursion_limit = "256"]

//! One-dependency proof for the Rust SDK.
//!
//! `end_to_end` spawns typed, raw, and async services through `Node` and
//! calls them with `Node::call_blocking`.
//!    The test uses `dreamvm_test::LiveVm` plus the facade's `Node`, without
//!    reaching into scheduler setup or constructing `$gen_call` envelopes.

#![cfg(feature = "beam")]

mod end_to_end {
    // Typed callbacks use the prelude. The raw ETF callback opts into the
    // lower-level process vocabulary explicitly.
    use dreamvm_native::prelude::*;
    use dreamvm_native::process::raw::{
        Action, Call, CallReply, Context as Ctx, EtfTerm, GenServer,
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

        fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
            Action::Continue { state }
        }

        fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
            Action::Continue { state }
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
    #[term(tuple)]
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
        fn handle_call(
            &mut self,
            req: AddPair,
            _: &mut ServiceContext<'_>,
        ) -> TypedCallReply<i64, Self> {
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
        ) -> TypedCallReply<Total, Self> {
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

    #[derive(Clone, Debug, Decode, Encode, Request)]
    #[reply((u64, Vec<u64>))]
    enum FiberEcho {
        Payload { sequence: u64, words: Vec<u64> },
    }

    #[test]
    fn fiber_replies_survive_collection_with_queued_concurrent_calls() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("start caller runtime");
        let vm = Vm::start_blocking(
            VmConfig::new()
                .tokio_handle(runtime.handle().clone())
                .thread_ceiling(1),
        )
        .expect("start Fiber VM");
        let process = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::fiber(|fiber| {
                    loop {
                        if let Delivery::Call {
                            msg: FiberEcho::Payload { sequence, words },
                            from,
                        } = fiber.recv::<FiberEcho>()
                        {
                            fiber.reply(from, (sequence, words)).expect("publish reply");
                        }
                    }
                })
                .stack_size(128 * 1024),
            )
            .expect("start Fiber echo");
        let gc_count = || {
            let (collections, _, _): (u64, u64, u64) = vm
                .node()
                .eval_blocking(
                    "erlang",
                    "statistics",
                    &[atom("garbage_collection")],
                    CALL_TIMEOUT,
                )
                .expect("read collection count");
            collections
        };
        let before = gc_count();
        runtime.block_on(async {
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
            let mut callers = tokio::task::JoinSet::new();
            for caller in 0_u64..8 {
                let process = process.clone();
                let barrier = barrier.clone();
                callers.spawn(async move {
                    for round in 0_u64..4 {
                        let sequence = caller * 4 + round;
                        let words = vec![sequence; 48];
                        barrier.wait().await;
                        let reply = process
                            .call(
                                FiberEcho::Payload {
                                    sequence,
                                    words: words.clone(),
                                },
                                CALL_TIMEOUT,
                            )
                            .await
                            .expect("queued Fiber call completes");
                        assert_eq!(reply, (sequence, words));
                    }
                });
            }
            while let Some(result) = callers.join_next().await {
                result.expect("caller completes");
            }
        });
        assert!(
            gc_count() > before,
            "queued request and reply graphs cause collection"
        );
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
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
