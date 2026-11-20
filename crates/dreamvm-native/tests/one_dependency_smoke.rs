//! One-dependency proof for the Rust SDK.
//!
//! `end_to_end` spawns typed services and process homes through `Node` and
//! calls them with `Node::call_blocking`, using only the facade: no scheduler
//! setup and no hand-built `$gen_call` envelopes.

#![cfg(feature = "beam")]

mod end_to_end {
    use dreamvm_native::prelude::*;
    use dreamvm_native::process::{CallError, NodeDestError};

    const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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

    // The one-shot typed-value shortcut remains useful when an already-built
    // anonymous value needs no policy. Reusable services use `ServiceSpec`.
    #[test]
    fn a_prelude_defined_typed_gen_server_answers_a_real_gen_server_call() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("boot VM");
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

        let foreign =
            dream_b
                .node()
                .call_blocking(&counter_a, AddPair { a: 100, b: 100 }, CALL_TIMEOUT);
        assert!(
            matches!(
                foreign,
                Err(CallError::Destination(
                    NodeDestError::ForeignProcessHandle { .. }
                ))
            ),
            "another VM's Node must reject a foreign process handle"
        );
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

        let stale =
            dream_c
                .node()
                .call_blocking(&counter_a, AddPair { a: 100, b: 100 }, CALL_TIMEOUT);
        assert!(
            matches!(
                stale,
                Err(CallError::Destination(
                    NodeDestError::ForeignProcessHandle { .. }
                ))
            ),
            "a stopped VM's handle must not reach a later VM's colliding pid"
        );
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
    fn fiber_replies_survive_queued_concurrent_calls() {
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
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    // A prelude-defined async process can answer a typed call through its
    // context and be addressed by its registered name.
    #[test]
    fn a_prelude_defined_async_tier_process_answers_a_call() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("boot VM");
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
