//! C3b one-dependency proof: a native author reaches the WHOLE surface through
//! a single `dreamvm-native` dependency.
//!
//! Two proofs:
//!
//! 1. `author_surface` -- every author-facing type / trait / derive / spawn
//!    entry point is NAMED using ONLY `dreamvm_native::prelude`. If the curated
//!    prelude ever drops a piece an author needs, this stops compiling. This is
//!    the true "one dependency is enough" gate: the module glob-imports the
//!    prelude and nothing else.
//!
//! 2. `end_to_end` -- a `GenServer` service DEFINED with only prelude imports,
//!    SPAWNED via the prelude's `spawn_gen_server`, and CALLED through a real
//!    `gen_server:call` wire round trip. The scheduler bootstrap and the
//!    `$gen_call` term construction are the EXISTING test machinery (the same
//!    harness `dreamvm-host-runtime`'s `gen_server_roundtrip` uses) -- the
//!    embedder's surface, pending the persistent-Vm / `Node` handle seam
//!    (`docs/rust-interop/07-assembly.md`). The AUTHOR's code names nothing but
//!    the prelude.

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
    type NamesConvError = ConvError;
    type NamesBigInt = BigInt;
    type NamesIoData = IoData;
    fn names_decode_ref<'a, T: DecodeRef<'a>>() {}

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

    // --- process homes: the gen_server + supervisor spawn surface and its
    //     companion types (the erly cores the C1 host API speaks). ---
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
    type NamesEtfTerm = EtfTerm;
    type NamesAtom = Atom;
    type NamesPid = Pid;
    type NamesScheduler = Scheduler;
    type NamesChildSpec = ChildSpec;
    type NamesRestartStrategy = RestartStrategy;
    type NamesChildFactory = ChildFactory;
    type NamesChildSpawnError = ChildSpawnError;
    type NamesSupervisedChildSpec = SupervisedChildSpec;

    fn names_spawn_entry_points() {
        // `spawn_supervisor` is a concrete fn item -- binding it proves the
        // symbol resolves through the prelude. (`spawn_gen_server` is exercised
        // for real in `end_to_end` below.)
        let _sup = spawn_supervisor;
        let _gs = spawn_gen_server::<super::end_to_end::Counter>;
    }

    // --- resources: the handle + the owner-down hook. ---
    type NamesResource<T> = Resource<T>;
    fn names_on_owner_down<T: OnOwnerDown>() {}
    // The `#[resource]` attribute macro is re-exported too (proven by the glob
    // import compiling); applying it needs a full ResourceState type, which the
    // Phase-D resource tests own.
}

// ===========================================================================
// Proof 2: define + spawn + call a gen_server, author code prelude-only.
// ===========================================================================
mod end_to_end {
    // The AUTHOR's imports: only the prelude.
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
            match &envelope.request {
                EtfTerm::Atom(a) if a.as_str() == "get" => CallReply::Reply {
                    reply_term: EtfTerm::Integer(state as i32),
                    state,
                },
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

    // -----------------------------------------------------------------------
    // The EXISTING test machinery (the embedder's surface): boot a real
    // Scheduler and drive the `$gen_call` wire round trip. Not author surface.
    // -----------------------------------------------------------------------
    use std::time::Duration;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_mailbox::RecvResult;
    use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
    use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
    use erly_symbols::Ref as ErlRef;
    use tokio::runtime::Runtime;

    const NODE: &str = "dream@127.0.0.1";

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn atom_term(s: &str) -> DreamTerm {
        DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
    }

    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime builds")
    }

    fn whereis(sched: &Scheduler, name: &str) -> Pid {
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("{name} must resolve to a pid, got {other:?}"),
        }
    }

    /// A `gen_server:call(server, request)` round trip; returns the int reply.
    fn call_int(sched: &mut Scheduler, server: &Pid, request: DreamTerm, seq: u32) -> i64 {
        let caller = sched.process_table_mut().spawn(SpawnOpts::default());
        sched.process_table_mut().get_mut(&caller).unwrap().status = ProcessStatus::Waiting;
        let mref = ErlRef::new(atom(NODE), 0, &[seq, 0, 0]).expect("ref");

        // The exact `{'$gen_call', {Caller, Mref}, Request}` wire term.
        let envelope = DreamTerm::tuple(vec![
            atom_term("$gen_call"),
            DreamTerm::tuple(vec![
                DreamTerm::pid(dreamvm_term::Pid::new(caller.clone())),
                DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
            ]),
            request,
        ]);
        assert!(
            sched.process_table_mut().send(server, envelope),
            "gen_call must enqueue into the server's mailbox"
        );

        for _ in 0..400 {
            let _ = sched.run_one();
            let proc = sched
                .process_table_mut()
                .get_mut(&caller)
                .expect("caller alive");
            if let RecvResult::Consumed(msg) = proc.inbox.try_receive(|t| {
                matches!(t.view(), ReprView::Tuple(p) if p.len() == 2
                    && matches!(p[0].view(), ReprView::Ref(r) if r.inner() == &mref))
            }) {
                let ReprView::Tuple(pair) = msg.view() else {
                    unreachable!("matched a 2-tuple")
                };
                return match pair[1].view() {
                    ReprView::Int(n) => n,
                    other => panic!("expected an integer reply, got {other:?}"),
                };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("reply never reached the caller");
    }

    #[test]
    fn a_prelude_defined_gen_server_answers_a_real_gen_server_call() {
        let rt = runtime();
        let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

        // Spawn through the prelude's `spawn_gen_server`.
        let pid =
            spawn_gen_server::<Counter>(&mut sched, atom("counter"), EtfTerm::Nil, rt.handle())
                .expect("spawn counter");
        assert_eq!(
            pid,
            whereis(&sched, "counter"),
            "the service registers under its name atomically"
        );

        // {add, 5} -> 5, {add, 7} -> 12, get -> 12: a real call round trip.
        assert_eq!(
            call_int(
                &mut sched,
                &pid,
                DreamTerm::tuple(vec![atom_term("add"), DreamTerm::from(5_i64)]),
                1,
            ),
            5
        );
        assert_eq!(
            call_int(
                &mut sched,
                &pid,
                DreamTerm::tuple(vec![atom_term("add"), DreamTerm::from(7_i64)]),
                2,
            ),
            12
        );
        assert_eq!(call_int(&mut sched, &pid, atom_term("get"), 3), 12);

        drop(rt);
    }
}
