use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until,
};
use erly_dist::blocking::DistConnection;
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::supervisor::blocking::{
    ChildState, StartChildResult, SupervisorClient, SupervisorClientError,
};
use erly_inspect::supervisor::{
    ChildMutationReason, ChildSpec, ChildSpecType, ChildStart, Modules, Restart, Shutdown,
    sup_local,
};
use erly_symbols::{Atom, Pid};

fn kernel_sup_ref() -> Term {
    Term::Atom(Atom::from_utf8(b"kernel_sup").unwrap())
}

fn connect_to_fixture(fixture: &OtpFixture) -> SupervisorClient {
    let client_name = crate::unique_client_name("supclient");
    fixture
        .connect_live_with_retry(
            &client_name,
            std::time::Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(kernel_sup_ref()) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorClientError::NodeDown { .. })
                | Err(SupervisorClientError::RpcTimeout { .. })
                | Err(SupervisorClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorClient within 10s")
}

fn unknown_child_id() -> Term {
    Term::Atom(Atom::from_utf8(b"no_such_child_erly_xyz").unwrap())
}

/// End-to-end test: `which_children` / `count_children` / `get_childspec`
/// against a real OTP node's `kernel_sup`, which is always present.
///
/// `kernel_sup` is started by the kernel application on every OTP node and
/// always has at least one child. Using it as the test subject means no
/// custom callback module or boot-eval is required.
#[test]
fn supervisor_live_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return; // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(fixture);
    let sup = kernel_sup_ref();

    // -- which_children(kernel_sup) -> non-empty list --
    // Poll to handle the transient boot race where dist is up but
    // kernel_sup hasn't registered yet.
    let children = poll_until(
        || match live.which_children(sup.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children(kernel_sup): {msg}"));

    eprintln!("which_children(kernel_sup): {} entries", children.len());
    assert!(
        !children.is_empty(),
        "kernel_sup should have children; got empty list"
    );

    // kernel_sup is not simple_one_for_one, so all child ids should be
    // non-undefined atoms (i.e. not the `undefined` sentinel).
    for child in &children {
        assert!(
            !matches!(&child.id, Term::Atom(a) if a.as_str() == "undefined"),
            "kernel_sup children should have non-undefined ids; got {child:?}"
        );
        eprintln!(
            "  child id={:?} state={:?} type={:?}",
            child.id, child.child, child.child_type
        );
    }

    // kernel_sup has standard supervised workers; at least one child must be
    // alive (ChildState::Pid) once boot has settled.
    assert!(
        children
            .iter()
            .any(|c| matches!(c.child, ChildState::Pid(_))),
        "kernel_sup should have at least one alive child; got {children:?}"
    );

    // -- count_children(kernel_sup) -> specs >= 1 --
    let counts = live.count_children(sup.clone()).expect("count_children");
    eprintln!("count_children(kernel_sup): {counts:?}");
    assert!(
        counts.specs >= 1,
        "count_children(kernel_sup).specs should be >= 1; got {counts:?}"
    );

    // -- get_childspec(kernel_sup, first_child_id) -> Some(spec) --
    {
        let first_id = &children[0].id;
        let spec_result = live
            .get_childspec(sup.clone(), first_id.clone())
            .expect("get_childspec");
        eprintln!(
            "get_childspec(kernel_sup, {:?}): {:?}",
            first_id, spec_result
        );
        assert!(
            spec_result.is_some(),
            "get_childspec for known child id should return Some(spec); got None"
        );
    }

    // -- get_childspec(kernel_sup, no_such_child_erly_xyz) -> None --
    let not_found = live
        .get_childspec(sup, unknown_child_id())
        .expect("get_childspec(unknown)");
    eprintln!("get_childspec(unknown): {not_found:?}");
    assert!(
        not_found.is_none(),
        "get_childspec for unknown child id should return None; got {not_found:?}"
    );

    live.close();
}

/// `get_callback_module(Pid)` against `kernel_sup` on a real OTP node.
///
/// `kernel_sup` is started by `kernel:init/1` as
/// `supervisor:start_link({local, kernel_sup}, kernel, [])`, so its
/// callback module is `kernel`. The function takes a `pid()`, so we first
/// resolve `kernel_sup`'s pid via `erlang:whereis/1`, then query.
#[test]
fn supervisor_live_get_callback_module_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return; // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(fixture);

    // Resolve kernel_sup's pid via erlang:whereis(kernel_sup). Poll because
    // the registered name can lag dist coming up during boot.
    let whereis_args = Term::List {
        elements: vec![Term::Atom(Atom::from_utf8(b"kernel_sup").unwrap())],
        tail: Box::new(Term::Nil),
    };
    let kernel_sup_pid: Pid = poll_until(
        || match &one_shot_rpc(fixture, "erlang", "whereis", whereis_args.clone()) {
            Term::Pid(pid) => PollStep::Found(pid.clone()),
            // `undefined` (not yet registered) -> keep polling.
            Term::Atom(a) if a.as_str() == "undefined" => PollStep::NotYet,
            other => PollStep::Fatal(format!("whereis(kernel_sup) returned {other:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("whereis(kernel_sup): {msg}"));
    eprintln!("kernel_sup pid: {kernel_sup_pid:?}");

    // get_callback_module(kernel_sup_pid) -> 'kernel'.
    let module = live
        .get_callback_module(kernel_sup_pid)
        .expect("get_callback_module(kernel_sup)");
    eprintln!("get_callback_module(kernel_sup): {}", module.as_str());
    assert_eq!(
        module.as_str(),
        "kernel",
        "kernel_sup's callback module is `kernel` (supervisor:start_link(..., kernel, []))"
    );

    live.close();
}

// ---------------------------------------------------------------------------
// Custom supervisor used in the destructive-verb test.
//
// Named `erly_sup_realotp_subject` so it cannot collide with any OTP system
// module. The child spec uses `timer:sleep(infinity)` as the start function
// which gives a persistent worker pid without requiring a custom worker module.
// The supervisor registers itself under its module name.
// ---------------------------------------------------------------------------

// Design notes on starting a supervisor from an RPC / spawn context:
//
// - `timer:sleep(infinity)` as a child start MFA does NOT work: supervisors
//   require the start function to return {ok, Pid}, and sleep/1 never returns.
// - `supervisor:start_link` links the supervisor's parent to the calling
//   process. Supervisors trap exits, so when the calling process exits
//   (even with 'normal'), the supervisor sees {'EXIT', Parent, normal} and
//   shuts down immediately.
// - The correct pattern for a standalone test supervisor: the process that
//   calls start_link must block forever AFTER the call returns, so the
//   supervisor's parent stays alive for the duration of the test.
//
// `start_and_block/0` is exported for erlang:spawn/3. It calls start_link
// (which registers the supervisor and starts its child), then blocks in a
// receive loop. The supervisor's parent is the spawned process which stays
// alive as long as the fixture node is alive.
const SUPERVISOR_SOURCE: &str = "\
-module(erly_sup_realotp_subject).
-behaviour(supervisor).
-export([start_link/0, start_and_block/0, init/1, worker_start/0, worker_loop/0]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

start_and_block() ->
    case supervisor:start_link({local, ?MODULE}, ?MODULE, []) of
        {ok, _Sup} ->
            receive stop -> ok end;
        %% A lost RPC reply makes the one-shot driver retry erlang:spawn/3
        %% without reconciling the first attempt. The first attempt owns the
        %% registered name; this duplicate exits instead of crashing the
        %% fixture (its abnormal link exit does not reach the winning
        %% supervisor's parent).
        {error, {already_started, _Sup}} ->
            exit(normal)
    end.

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 10},
    ChildSpec = #{id => worker1,
                  start => {?MODULE, worker_start, []},
                  restart => permanent,
                  shutdown => 5000,
                  type => worker,
                  modules => [?MODULE]},
    {ok, {SupFlags, [ChildSpec]}}.

worker_start() ->
    Pid = proc_lib:spawn_link(fun() -> ?MODULE:worker_loop() end),
    {ok, Pid}.

worker_loop() ->
    receive _ -> ok after infinity -> ?MODULE:worker_loop() end.
";

/// Make a one-shot RPC call to `Module:Function(Args)` on the fixture peer.
/// Retries transient connect/send/poll failures on a fresh connection until
/// the 20s overall deadline; panics if no reply has arrived by then. Note
/// that a timed-out attempt whose call still executed on the peer is NOT
/// reconciled before resubmission -- fixture-side subjects spawned through
/// this helper therefore handle a duplicate start (see `start_and_block`).
fn one_shot_rpc(fixture: &OtpFixture, module: &str, function: &str, args: Term) -> Term {
    let peer = fixture.peer_node_name();
    let mut opts = fixture.connect_options();
    opts.connect_timeout = Duration::from_secs(5);
    let overall_deadline = Instant::now() + Duration::from_secs(20);
    let module_atom = Atom::from_utf8(module.as_bytes()).expect("module atom");
    let function_atom = Atom::from_utf8(function.as_bytes()).expect("function atom");
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        assert!(
            Instant::now() < overall_deadline,
            "one_shot_rpc: deadline exceeded after {attempt} attempts"
        );
        let client_name = crate::unique_client_name("suprpc");
        let local_id = fixture.local_identity(&client_name);
        let mut conn = match erly_dist::blocking::connect(&local_id, &peer, fixture.cookie(), &opts)
        {
            Ok(c) => c,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let lc = match LocalCaller::try_from(&local_id) {
            Ok(lc) => lc,
            Err(_) => panic!("one_shot_rpc: could not build LocalCaller"),
        };
        let mut rpc = Rpc::new(lc, false);
        let (pending_id, msg) = rpc.call(module_atom.clone(), function_atom.clone(), args.clone());
        if DistConnection::send(&mut conn, msg).is_err() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let attempt_deadline = (Instant::now() + Duration::from_secs(5)).min(overall_deadline);
        let result = loop {
            let now = Instant::now();
            if now >= attempt_deadline {
                break None;
            }
            let remaining = attempt_deadline.saturating_duration_since(now);
            let events =
                match DistConnection::poll(&mut conn, remaining.min(Duration::from_millis(200))) {
                    Ok(v) => v,
                    Err(_) => break None,
                };
            for ev in events {
                rpc.on_event(ev);
            }
            // The peer's rpc worker monitors our synthesised caller pid, and
            // the state machine answers its MONITOR_P with a queued
            // MONITOR_P_EXIT that only reaches the wire if this driver
            // drains it -- the same contract as the cover fixture driver.
            let mut outbound_ok = true;
            while let Some(out) = rpc.take_outbound() {
                if DistConnection::send(&mut conn, out).is_err() {
                    outbound_ok = false;
                    break;
                }
            }
            if !outbound_ok {
                break None;
            }
            match rpc.poll(pending_id) {
                Status::Ready(reply) => break Some(reply),
                Status::Pending => continue,
                Status::Unknown => break None,
            }
        };
        if let Some(reply) = result {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Destructive-verb round-trip: `terminate_child` / `restart_child` /
/// `delete_child` against a real OTP supervisor loaded via
/// `OtpFixture::compile_and_load`.
///
/// Sequence:
/// 1. Compile and load `erly_sup_realotp_subject` (one_for_one supervisor
///    with a single `worker1` child running `timer:sleep(infinity)`).
/// 2. Start the supervisor via a one-shot RPC.
/// 3. `which_children` confirms one entry for `worker1` with a live pid.
/// 4. `terminate_child(sup, worker1)` returns `Ok(())`.
/// 5. `which_children` confirms `worker1` is `ChildState::Undefined`.
/// 6. `restart_child(sup, worker1)` returns `Ok(RestartChildOk { child: Some(_), info: None })`.
/// 7. `terminate_child(sup, worker1)` again (prerequisite for delete).
/// 8. `delete_child(sup, worker1)` returns `Ok(())`.
/// 9. Final `which_children` returns an empty list.
/// 10. `delete_child(sup, nonexistent)` returns `ChildMutationFailed { reason: NotFound }`.
///
/// The fixture uses a distinct EPMD short name (`suptestdestr`) from the
/// existing `suptest` fixture so both can run in parallel without
/// EPMD-colliding.
#[test]
fn supervisor_live_destructive_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("suptestdestr");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // Compile and load the supervisor module onto the peer.
    let module_atom = fixture
        .compile_and_load(SUPERVISOR_SOURCE)
        .expect("compile_and_load erly_sup_realotp_subject");
    eprintln!("loaded module: {}", module_atom.as_str());

    // Start the supervisor via `erlang:spawn/3` (not `start_link`).
    //
    // `supervisor:start_link/3` links the supervisor's parent to the calling
    // process. When called from an RPC, the calling process is the transient
    // rpc group leader; when the dist connection drops (triggering a retry),
    // the rpc process exits and kills the supervisor. Using `erlang:spawn/3`
    // instead means the spawned process becomes the supervisor's permanent
    // parent and stays alive (blocking inside `supervisor:start_link`) for
    // the lifetime of the supervisor. `erlang:spawn/3` returns a pid
    // immediately; we synchronize via `wait_for_registered_name` which polls
    // `erlang:whereis` on the peer until `erly_sup_realotp_subject` appears.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(module_atom.clone()),
            Term::Atom(Atom::from_utf8(b"start_and_block").unwrap()),
            Term::Nil, // empty arg list for start_and_block/0
        ],
        tail: Box::new(Term::Nil),
    };
    let spawn_reply = one_shot_rpc(&fixture, "erlang", "spawn", spawn_args);
    eprintln!("erlang:spawn reply: {spawn_reply:?}");
    assert!(
        matches!(spawn_reply, Term::Pid(_)),
        "erlang:spawn should return a Pid, got {spawn_reply:?}"
    );

    // Wait for the supervisor to register itself under its module name.
    let registered =
        fixture.wait_for_registered_name(module_atom.as_str(), Duration::from_secs(10));
    assert!(
        registered,
        "supervisor did not register itself as {} within 10s",
        module_atom.as_str()
    );
    eprintln!("supervisor registered as {}", module_atom.as_str());

    let sup_name_atom = module_atom.clone();
    let sup_ref = sup_local(sup_name_atom.clone());
    let worker1_id = Term::Atom(Atom::from_utf8(b"worker1").unwrap());
    let nonexistent_id = Term::Atom(Atom::from_utf8(b"no_such_child_erly_xyz").unwrap());

    // Connect SupervisorClient; the sentinel confirms which_children resolves
    // (supervisor is fully initialised with its child spec).
    let mut live = fixture
        .connect_live_with_retry(
            "supclientdestr",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(sup_local(sup_name_atom.clone())) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorClientError::NodeDown { .. })
                | Err(SupervisorClientError::RpcTimeout { .. })
                | Err(SupervisorClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorClient within 10s");

    // -- which_children: one running worker1 entry --
    let children_before = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children before terminate: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children before terminate: {msg}"));

    eprintln!(
        "which_children before terminate: {} entries",
        children_before.len()
    );
    assert_eq!(
        children_before.len(),
        1,
        "expected 1 child, got {}",
        children_before.len()
    );
    let worker1_before = &children_before[0];
    eprintln!(
        "  worker1 id={:?} state={:?}",
        worker1_before.id, worker1_before.child
    );
    assert_eq!(
        worker1_before.id,
        worker1_id.clone(),
        "child id should be worker1 atom"
    );
    assert!(
        matches!(worker1_before.child, ChildState::Pid(_)),
        "worker1 should be alive (ChildState::Pid) before terminate; got {:?}",
        worker1_before.child
    );

    // -- terminate_child(sup, worker1) -> Ok(()) --
    live.terminate_child(sup_ref.clone(), worker1_id.clone())
        .expect("terminate_child worker1");
    eprintln!("terminate_child(worker1): ok");

    // -- which_children after terminate: worker1 is Undefined (spec still present) --
    let children_after_terminate = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if c.iter().any(|ch| matches!(ch.child, ChildState::Undefined)) => {
                PollStep::Found(c)
            }
            Ok(c) if c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children after terminate error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children after terminate: {msg}"));

    eprintln!(
        "which_children after terminate: {} entries",
        children_after_terminate.len()
    );
    // The spec is still in the supervisor; only the process is gone.
    assert_eq!(
        children_after_terminate.len(),
        1,
        "spec should remain after terminate; got {} entries",
        children_after_terminate.len()
    );
    let worker1_after_terminate = &children_after_terminate[0];
    assert!(
        matches!(worker1_after_terminate.child, ChildState::Undefined),
        "worker1 should be Undefined after terminate; got {:?}",
        worker1_after_terminate.child
    );
    eprintln!(
        "  worker1 state after terminate: {:?}",
        worker1_after_terminate.child
    );

    // -- restart_child(sup, worker1) -> Ok(RestartChildOk { child: Some(_), info: None }) --
    let restart_ok = live
        .restart_child(sup_ref.clone(), worker1_id.clone())
        .expect("restart_child worker1");
    eprintln!("restart_child(worker1): {restart_ok:?}");
    // timer:sleep/1 does not return extra info, so info should be None.
    assert_eq!(
        restart_ok.info, None,
        "timer:sleep start should not carry extra info; got {:?}",
        restart_ok.info
    );
    let restarted_pid = restart_ok
        .child
        .clone()
        .expect("worker1 restart should produce a live pid (start function returned {ok, Pid})");
    eprintln!("  restarted pid: {restarted_pid:?}");

    // -- terminate_child again (prerequisite for delete_child) --
    live.terminate_child(sup_ref.clone(), worker1_id.clone())
        .expect("second terminate_child worker1 before delete");
    eprintln!("second terminate_child(worker1): ok");

    // -- delete_child(sup, worker1) -> Ok(()) --
    live.delete_child(sup_ref.clone(), worker1_id.clone())
        .expect("delete_child worker1");
    eprintln!("delete_child(worker1): ok");

    // -- which_children final: empty list (spec removed) --
    let children_final = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children final: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children after delete: {msg}"));

    eprintln!(
        "which_children final (expect empty): {} entries",
        children_final.len()
    );
    assert!(
        children_final.is_empty(),
        "no children should remain after delete_child; got {:?}",
        children_final
    );

    // -- delete_child on nonexistent id -> ChildMutationFailed { reason: NotFound } --
    let delete_not_found = live
        .delete_child(sup_ref.clone(), nonexistent_id.clone())
        .unwrap_err();
    eprintln!("delete_child(nonexistent): {delete_not_found:?}");
    match &delete_not_found {
        SupervisorClientError::ChildMutationFailed {
            reason: ChildMutationReason::NotFound,
            ..
        } => {
            eprintln!("  correctly returned NotFound");
        }
        other => panic!("expected ChildMutationFailed(NotFound) for nonexistent id, got {other:?}"),
    }

    live.close();
}

// ---------------------------------------------------------------------------
// start_child: supervisor with no initial children (dynamic additions).
//
// Named `erly_sup_startchild_subject` to avoid EPMD / registered-name
// collisions with the existing `erly_sup_realotp_subject` fixture.
// The supervisor starts with an empty child list; start_child adds a child
// spec dynamically, which is the primary test surface.
// ---------------------------------------------------------------------------

const START_CHILD_SUPERVISOR_SOURCE: &str = "\
-module(erly_sup_startchild_subject).
-behaviour(supervisor).
-export([start_link/0, start_and_block/0, init/1,
         worker_start/0, worker_start/1, worker_loop/0]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

start_and_block() ->
    case supervisor:start_link({local, ?MODULE}, ?MODULE, []) of
        {ok, _Sup} ->
            receive stop -> ok end;
        %% A lost RPC reply makes the one-shot driver retry erlang:spawn/3
        %% without reconciling the first attempt. The first attempt owns the
        %% registered name; this duplicate exits instead of crashing the
        %% fixture (its abnormal link exit does not reach the winning
        %% supervisor's parent).
        {error, {already_started, _Sup}} ->
            exit(normal)
    end.

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 10},
    {ok, {SupFlags, []}}.

worker_start() ->
    Pid = proc_lib:spawn_link(fun() -> ?MODULE:worker_loop() end),
    {ok, Pid}.

worker_start(configured) ->
    worker_start().

worker_loop() ->
    receive _ -> ok after infinity -> ?MODULE:worker_loop() end.
";

/// Build a child spec `Term` (map form) for `start_child` tests.
///
/// Mirrors the child spec in `SUPERVISOR_SOURCE` but with a caller-supplied
/// id so each call site can pick a unique id.
fn make_child_spec_term(module_atom: &Atom, id_atom: Atom) -> Term {
    let start_mfa = Term::Tuple(vec![
        Term::Atom(module_atom.clone()),
        Term::Atom(Atom::from_utf8(b"worker_start").unwrap()),
        Term::Nil, // empty args list
    ]);
    Term::Map(vec![
        (
            Term::Atom(Atom::from_utf8(b"id").unwrap()),
            Term::Atom(id_atom),
        ),
        (Term::Atom(Atom::from_utf8(b"start").unwrap()), start_mfa),
        (
            Term::Atom(Atom::from_utf8(b"restart").unwrap()),
            Term::Atom(Atom::from_utf8(b"permanent").unwrap()),
        ),
        (
            Term::Atom(Atom::from_utf8(b"shutdown").unwrap()),
            Term::SmallInteger(100),
        ),
        (
            Term::Atom(Atom::from_utf8(b"type").unwrap()),
            Term::Atom(Atom::from_utf8(b"worker").unwrap()),
        ),
        (
            Term::Atom(Atom::from_utf8(b"modules").unwrap()),
            Term::List {
                elements: vec![Term::Atom(module_atom.clone())],
                tail: Box::new(Term::Nil),
            },
        ),
    ])
}

/// `start_child` round-trip against a real OTP supervisor.
///
/// Sequence:
/// 1. Compile and load `erly_sup_startchild_subject` (empty child list).
/// 2. Start the supervisor via `erlang:spawn/3`; wait for registration.
/// 3. `which_children` returns an empty list (no children yet).
/// 4. `start_child(sup, ChildSpec)` returns `Started { child: Some(pid) }`.
/// 5. `which_children` now shows one running child.
/// 6. `start_child(sup, same_id_spec)` returns `AlreadyStarted`.
///
/// Short name `supteststart` avoids EPMD collisions with `suptest` /
/// `suptestdestr` / `suptestcbmod`.
#[test]
fn supervisor_live_start_child_against_real_otp() {
    let spec = OtpNodeSpec::new("supteststart");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let module_atom = fixture
        .compile_and_load(START_CHILD_SUPERVISOR_SOURCE)
        .expect("compile_and_load erly_sup_startchild_subject");
    eprintln!("loaded module: {}", module_atom.as_str());

    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(module_atom.clone()),
            Term::Atom(Atom::from_utf8(b"start_and_block").unwrap()),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    let spawn_reply = one_shot_rpc(&fixture, "erlang", "spawn", spawn_args);
    eprintln!("erlang:spawn reply: {spawn_reply:?}");
    assert!(
        matches!(spawn_reply, Term::Pid(_)),
        "erlang:spawn should return a Pid, got {spawn_reply:?}"
    );

    let registered =
        fixture.wait_for_registered_name(module_atom.as_str(), Duration::from_secs(10));
    assert!(
        registered,
        "supervisor did not register itself as {} within 10s",
        module_atom.as_str()
    );
    eprintln!("supervisor registered as {}", module_atom.as_str());

    let sup_ref = sup_local(module_atom.clone());

    let mut live = fixture
        .connect_live_with_retry(
            "supclientstart",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(sup_local(module_atom.clone())) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorClientError::NodeDown { .. })
                | Err(SupervisorClientError::RpcTimeout { .. })
                | Err(SupervisorClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorClient within 10s");

    // -- which_children: empty (supervisor started with no children) --
    let children_before = live
        .which_children(sup_ref.clone())
        .expect("which_children");
    eprintln!(
        "which_children before start_child: {} entries",
        children_before.len()
    );
    assert!(
        children_before.is_empty(),
        "expected empty child list before start_child; got {:?}",
        children_before
    );

    // -- start_child with a new child spec --
    let worker2_atom = Atom::from_utf8(b"worker2").unwrap();
    let child_spec = make_child_spec_term(&module_atom, worker2_atom.clone());
    eprintln!("calling start_child with child spec for worker2");
    let start_result = live
        .start_child(sup_ref.clone(), child_spec.clone())
        .expect("start_child worker2");
    eprintln!("start_child(worker2): {start_result:?}");
    match &start_result {
        StartChildResult::Started { child: Some(_) } => {
            eprintln!("  correctly returned Started {{ child: Some(pid) }}");
        }
        other => panic!("expected Started {{ child: Some }}, got {other:?}"),
    }

    // -- which_children after start_child: one running entry --
    let children_after = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children after start_child: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children after start_child: {msg}"));

    eprintln!(
        "which_children after start_child: {} entries",
        children_after.len()
    );
    assert_eq!(
        children_after.len(),
        1,
        "expected 1 child after start_child; got {:?}",
        children_after
    );
    assert!(
        matches!(children_after[0].child, ChildState::Pid(_)),
        "worker2 should be alive (ChildState::Pid); got {:?}",
        children_after[0].child
    );

    // -- start_child with the same id again -> AlreadyStarted --
    let start_again = live
        .start_child(sup_ref.clone(), child_spec)
        .expect("start_child duplicate");
    eprintln!("start_child(worker2 duplicate): {start_again:?}");
    assert!(
        matches!(start_again, StartChildResult::AlreadyStarted { .. }),
        "expected AlreadyStarted on duplicate start_child; got {start_again:?}"
    );

    live.close();
}

// ---------------------------------------------------------------------------
// restart_child with ignore-returning start function -> {ok, undefined}.
//
// OTP's `handle_call({restart_child, ...}, ...)` arm at
// `supervisor.erl:1116-1122` reuses `do_start_child`, which routes
// `ignore` through `handle_do_start_child_i_result(ignore) -> {ok, undefined}`
// (`supervisor.erl:1049-1054`). The reply is then forwarded without an
// `is_pid` guard, so a child whose start function returns `ignore` produces
// `{ok, undefined}` on the wire. The decoder must accept that shape and
// surface it as `RestartChildOk { child: None, info: None }`.
//
// Short name `suptestignore` avoids EPMD collisions with the other
// supervisor fixtures.
// ---------------------------------------------------------------------------

// Two-phase start function: phase 1 (initial supervisor boot) returns
// {ok, Pid} so the child spec is retained; phase 2 (after we flip a
// persistent_term) returns `ignore`. Between the two phases we
// `terminate_child` so the spec stays put with pid=undefined, then
// `restart_child` invokes the start function in its ignore phase.
//
// We use `transient` so a normal exit (which `terminate_child` triggers
// via shutdown) keeps the spec (OTP only auto-removes specs for
// `temporary` children on natural exit).
const IGNORE_SUPERVISOR_SOURCE: &str = "\
-module(erly_sup_ignore_subject).
-behaviour(supervisor).
-export([start_link/0, start_and_block/0, init/1, controlled_start/0, worker_loop/0]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

start_and_block() ->
    case supervisor:start_link({local, ?MODULE}, ?MODULE, []) of
        {ok, _Sup} ->
            receive stop -> ok end;
        %% A lost RPC reply makes the one-shot driver retry erlang:spawn/3
        %% without reconciling the first attempt. The first attempt owns the
        %% registered name; this duplicate exits instead of crashing the
        %% fixture (its abnormal link exit does not reach the winning
        %% supervisor's parent).
        {error, {already_started, _Sup}} ->
            exit(normal)
    end.

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 10},
    ChildSpec = #{id => controlled_worker,
                  start => {?MODULE, controlled_start, []},
                  restart => transient,
                  shutdown => 100,
                  type => worker,
                  modules => [?MODULE]},
    {ok, {SupFlags, [ChildSpec]}}.

controlled_start() ->
    case persistent_term:get({?MODULE, mode}, normal) of
        ignore ->
            ignore;
        normal ->
            Pid = proc_lib:spawn_link(fun() -> ?MODULE:worker_loop() end),
            {ok, Pid}
    end.

worker_loop() ->
    receive _ -> ok after infinity -> ?MODULE:worker_loop() end.
";

/// `restart_child` against a child whose start function returns `ignore`.
///
/// OTP path: supervisor's child spec records `pid = undefined` for an
/// `ignore`-returning start at `init/1` time. `restart_child` calls
/// `do_start_child`, which again returns `ignore`, mapped to
/// `{ok, undefined}` by `handle_do_start_child_i_result`. The arm at
/// `supervisor.erl:1116-1122` forwards that reply unmodified. The decoder
/// must accept the `undefined` atom in the `Child` slot.
///
/// Pre-fix this case errored `UnexpectedReply`.
#[test]
fn supervisor_live_restart_child_ignore_returns_child_none() {
    let spec = OtpNodeSpec::new("suptestignore");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let module_atom = fixture
        .compile_and_load(IGNORE_SUPERVISOR_SOURCE)
        .expect("compile_and_load erly_sup_ignore_subject");
    eprintln!("loaded module: {}", module_atom.as_str());

    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(module_atom.clone()),
            Term::Atom(Atom::from_utf8(b"start_and_block").unwrap()),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    let spawn_reply = one_shot_rpc(&fixture, "erlang", "spawn", spawn_args);
    eprintln!("erlang:spawn reply: {spawn_reply:?}");
    assert!(
        matches!(spawn_reply, Term::Pid(_)),
        "erlang:spawn should return a Pid, got {spawn_reply:?}"
    );

    let registered =
        fixture.wait_for_registered_name(module_atom.as_str(), Duration::from_secs(10));
    assert!(
        registered,
        "supervisor did not register itself as {} within 10s",
        module_atom.as_str()
    );
    eprintln!("supervisor registered as {}", module_atom.as_str());

    let sup_ref = sup_local(module_atom.clone());
    let worker_id = Term::Atom(Atom::from_utf8(b"controlled_worker").unwrap());

    let mut live = fixture
        .connect_live_with_retry(
            "supclientignore",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(sup_local(module_atom.clone())) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorClientError::NodeDown { .. })
                | Err(SupervisorClientError::RpcTimeout { .. })
                | Err(SupervisorClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorClient within 10s");

    // -- Confirm initial spec exists (start function returned {ok, Pid}). --
    let initial = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children initial: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children initial: {msg}"));
    assert_eq!(initial.len(), 1, "expected one child spec at boot");
    assert!(
        matches!(initial[0].child, ChildState::Pid(_)),
        "controlled_worker should be alive after initial boot; got {:?}",
        initial[0].child
    );

    // -- Flip start mode to ignore via persistent_term --
    let set_mode_args = Term::List {
        elements: vec![
            Term::Tuple(vec![
                Term::Atom(module_atom.clone()),
                Term::Atom(Atom::from_utf8(b"mode").unwrap()),
            ]),
            Term::Atom(Atom::from_utf8(b"ignore").unwrap()),
        ],
        tail: Box::new(Term::Nil),
    };
    let put_reply = one_shot_rpc(&fixture, "persistent_term", "put", set_mode_args);
    eprintln!("persistent_term:put reply: {put_reply:?}");

    // -- terminate_child: spec stays (transient), pid goes undefined. --
    live.terminate_child(sup_ref.clone(), worker_id.clone())
        .expect("terminate_child controlled_worker");
    eprintln!("terminate_child(controlled_worker): ok");

    // -- restart_child now invokes controlled_start in ignore mode -> {ok, undefined} --
    let restart_ok = live
        .restart_child(sup_ref.clone(), worker_id.clone())
        .expect("restart_child controlled_worker");
    eprintln!("restart_child(controlled_worker): {restart_ok:?}");
    assert_eq!(
        restart_ok.child, None,
        "ignore-returning start should yield child: None; got {:?}",
        restart_ok.child
    );
    assert_eq!(
        restart_ok.info, None,
        "ignore-returning start does not carry extra info; got {:?}",
        restart_ok.info
    );

    live.close();
}

// ---------------------------------------------------------------------------
// Typed ChildSpec builder: start_child_typed against a real OTP supervisor.
//
// Uses the same `START_CHILD_SUPERVISOR_SOURCE` (empty child list) and the
// same `start_and_block/0` / `erlang:spawn/3` pattern as the raw-Term test
// above. A separate EPMD short name (`suptesttyped`) avoids EPMD collisions.
// ---------------------------------------------------------------------------

/// `start_child_typed` round-trip: typed ChildSpec builder -> live OTP node.
///
/// Sequence:
/// 1. Compile and load `erly_sup_startchild_subject` (empty child list).
/// 2. Start the supervisor via `erlang:spawn/3`; wait for registration.
/// 3. `which_children` returns an empty list (no children yet).
/// 4. Build a `ChildSpec` via the typed builder; call `start_child_typed`.
/// 5. `start_child_typed` returns `Started { child: Some(pid) }`.
/// 6. `which_children` shows one running entry (confirms the spec was accepted
///    by OTP's `do_check_childspec/2`).
/// 7. `start_child_typed` with the same id returns `AlreadyStarted` (verifies
///    the idempotency path round-trips through the typed builder too).
///
/// The key assertion is that the map-form output of `ChildSpec::encode` is
/// accepted by a live OTP supervisor without modification.
#[test]
fn supervisor_live_start_child_typed_builder_against_real_otp() {
    let spec = OtpNodeSpec::new("suptesttyped");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let module_atom = fixture
        .compile_and_load(START_CHILD_SUPERVISOR_SOURCE)
        .expect("compile_and_load erly_sup_startchild_subject");
    eprintln!("loaded module: {}", module_atom.as_str());

    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(module_atom.clone()),
            Term::Atom(Atom::from_utf8(b"start_and_block").unwrap()),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    let spawn_reply = one_shot_rpc(&fixture, "erlang", "spawn", spawn_args);
    eprintln!("erlang:spawn reply: {spawn_reply:?}");
    assert!(
        matches!(spawn_reply, Term::Pid(_)),
        "erlang:spawn should return a Pid, got {spawn_reply:?}"
    );

    let registered =
        fixture.wait_for_registered_name(module_atom.as_str(), Duration::from_secs(10));
    assert!(
        registered,
        "supervisor did not register itself as {} within 10s",
        module_atom.as_str()
    );
    eprintln!("supervisor registered as {}", module_atom.as_str());

    let sup_ref = sup_local(module_atom.clone());

    let mut live = fixture
        .connect_live_with_retry(
            "supclienttyped",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(sup_local(module_atom.clone())) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorClientError::NodeDown { .. })
                | Err(SupervisorClientError::RpcTimeout { .. })
                | Err(SupervisorClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorClient within 10s");

    // -- which_children: empty (supervisor started with no children) --
    let children_before = live
        .which_children(sup_ref.clone())
        .expect("which_children before typed start_child");
    assert!(
        children_before.is_empty(),
        "expected empty child list before typed start_child; got {:?}",
        children_before
    );
    eprintln!(
        "which_children before typed start_child: {} entries",
        children_before.len()
    );

    // Build a ChildSpec via the typed builder.
    let worker3_atom = Atom::from_utf8(b"worker3").unwrap();
    let start = ChildStart::new(
        module_atom.clone(),
        Atom::from_utf8(b"worker_start").unwrap(),
        vec![Term::Atom(Atom::known("configured"))],
    );
    let typed_spec = ChildSpec::new(Term::Atom(worker3_atom.clone()), start)
        .with_restart(Restart::Permanent)
        .with_shutdown(Shutdown::Millis(100))
        .with_child_type(ChildSpecType::Worker)
        .with_modules(Modules::List(vec![module_atom.clone()]));
    eprintln!("calling start_child_typed with typed builder for worker3");

    // -- start_child_typed -> Started { child: Some(pid) } --
    let start_result = live
        .start_child_typed(sup_ref.clone(), &typed_spec)
        .expect("start_child_typed worker3");
    eprintln!("start_child_typed(worker3): {start_result:?}");
    match &start_result {
        StartChildResult::Started { child: Some(_) } => {
            eprintln!("  correctly returned Started {{ child: Some(pid) }}");
        }
        other => panic!("expected Started {{ child: Some }}, got {other:?}"),
    }

    // -- which_children after typed start_child: one running entry --
    let children_after = poll_until(
        || match live.which_children(sup_ref.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children after typed start_child: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children after typed start_child: {msg}"));

    eprintln!(
        "which_children after typed start_child: {} entries",
        children_after.len()
    );
    assert_eq!(
        children_after.len(),
        1,
        "expected 1 child after typed start_child; got {:?}",
        children_after
    );
    assert!(
        matches!(children_after[0].child, ChildState::Pid(_)),
        "worker3 should be alive (ChildState::Pid); got {:?}",
        children_after[0].child
    );

    // -- start_child_typed again with the same id -> AlreadyStarted --
    let start_again = live
        .start_child_typed(sup_ref.clone(), &typed_spec)
        .expect("typed start_child duplicate");
    eprintln!("start_child_typed(worker3 duplicate): {start_again:?}");
    assert!(
        matches!(start_again, StartChildResult::AlreadyStarted { .. }),
        "expected AlreadyStarted on duplicate typed start_child; got {start_again:?}"
    );

    // -- terminate_child + delete_child (cleanup discipline) --
    live.terminate_child(sup_ref.clone(), Term::Atom(worker3_atom.clone()))
        .expect("terminate_child worker3");
    eprintln!("terminate_child(worker3): ok");

    live.delete_child(sup_ref.clone(), Term::Atom(worker3_atom.clone()))
        .expect("delete_child worker3");
    eprintln!("delete_child(worker3): ok");

    live.close();
}
