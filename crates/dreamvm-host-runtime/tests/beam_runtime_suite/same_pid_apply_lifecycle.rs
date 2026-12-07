//! A same-pid apply ends with its process. BEAM code that runs as a Rust
//! process cannot be abandoned midway: dropping the Rust side kills the
//! process, a kill or `max_heap_size` kill ends it without resuming Rust, and
//! a VM stop retires what the process held exactly once.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "tokio")]
use std::sync::mpsc;
#[cfg(all(feature = "fiber", feature = "tokio"))]
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use dreamvm_core_word::RawWord;
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::ProcessSpec;
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::raw_gen_server::{self, EtfTerm};
use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, Node, ProcessHandle, ServiceContext, ServiceSpec,
    ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
};
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::{Delivery, DownObject};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use dreamvm_nif::imports::ImportError;
#[cfg(all(feature = "fiber", feature = "tokio"))]
use dreamvm_resources::NifResource;
#[cfg(all(feature = "fiber", feature = "tokio"))]
use dreamvm_resources::core_resource::{CoreOnOwnerDown, CoreResource};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAILBOX: &str = "convergence_apply_mailbox";
const MIXED: &str = "convergence_mixed_target";

/// A VM with OTP on its code path and the apply fixtures loaded.
fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(MAILBOX).to_vec())
            .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(MIXED).to_vec()),
    )
    .expect("VM boots")
}

/// The async apply paths answer on a tokio executor.
#[cfg(feature = "tokio")]
fn caller() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("caller runtime")
}

/// Counts drops of the value it is moved into.
struct DropCount(Arc<AtomicUsize>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn count(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::SeqCst)
}

/// `process_info(Pid, current_function)` names `function` in `module`.
/// A failed or timed-out request is a broken probe, not a "not yet": surface
/// it. An `undefined` answer, whether the pid runs elsewhere or has already
/// terminated, counts as a non-match.
/// Each request is bounded by the wait's remaining budget so a wedged VM
/// reports at the deadline.
fn runs(node: &Node, pid: &Pid, module: &str, function: &str, timeout: Duration) -> bool {
    let info = node
        .eval_blocking::<_, OwnedTerm>(
            "erlang",
            "process_info",
            &[
                OwnedTerm::encode(pid).expect("pid"),
                OwnedTerm::from_atom(atom("current_function")),
            ],
            timeout,
        )
        .expect("process_info/2 answers");
    match info.decode::<(Atom, (Atom, Atom, i64))>() {
        Ok((_, (m, f, _))) => m == atom(module) && f == atom(function),
        Err(_) => false,
    }
}

fn wait_until_runs(node: &Node, pid: &Pid, module: &str, function: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "{module}:{function} never ran");
        if runs(node, pid, module, function, remaining) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A watcher that monitors the pid it is sent, acknowledges it, reports when
/// `recv_then_reply` runs there, and then reports the `DOWN` reason.
#[cfg(feature = "tokio")]
fn watcher(node: &Node) -> (Pid, mpsc::Receiver<&'static str>, mpsc::Receiver<String>) {
    let (running_tx, running) = mpsc::channel();
    let (down_tx, down) = mpsc::channel();
    let watcher_node = node.clone();
    let pid = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let Some(Delivery::Info(target)) = ctx.recv::<Pid>() else {
                panic!("the watcher is sent a pid");
            };
            ctx.monitor(&target).expect("monitor");
            ctx.send(&target, atom("watching")).expect("acknowledge");
            wait_until_runs(&watcher_node, &target, MIXED, "recv_then_reply");
            let _ = running_tx.send("running");
            match ctx.recv_timeout::<OwnedTerm>(TIMEOUT) {
                Ok(Delivery::Down {
                    object: DownObject::Pid(pid),
                    reason,
                    ..
                }) if pid == target => {
                    let _ = down_tx.send(reason.as_atom().expect("atom").as_str().to_owned());
                }
                other => panic!("expected the DOWN, got {other:?}"),
            }
            Ok(())
        }))
        .expect("watcher starts")
        .pid()
        .clone();
    (pid, running, down)
}

/// Polls `running` from the caller's executor until it reports. A closed
/// channel means the watcher died before the apply ran; that is a failure.
#[cfg(feature = "tokio")]
async fn until(running: &mpsc::Receiver<&'static str>) {
    loop {
        match running.try_recv() {
            Ok(_) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("the watcher died before the apply ran")
            }
            Err(mpsc::TryRecvError::Empty) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
}

#[test]
#[cfg(feature = "tokio")]
fn dropping_a_body_while_its_apply_runs_kills_the_process() {
    let vm = boot();
    let node = vm.node().clone();
    let (watcher, running, down) = watcher(&node);
    caller().block_on(async {
        tokio::select! {
            _ = node.with_process(async |ctx| {
                ctx.send(&watcher, ctx.self_pid()).expect("announce");
                let _ = ctx.recv::<Atom>().await;
                let _ = ctx.apply::<_, OwnedTerm>(MIXED, "recv_then_reply", &[60_000_i64]).await;
            }) => panic!("the apply waits for a ping that never comes"),
            () = until(&running) => {}
        }
    });
    assert_eq!(down.recv_timeout(TIMEOUT).expect("DOWN"), "killed");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "tokio")]
fn abandoning_a_running_apply_kills_the_process() {
    let vm = boot();
    let node = vm.node().clone();
    let (watcher, running, down) = watcher(&node);
    let outcome = caller().block_on(node.with_process(async |ctx| {
        ctx.send(&watcher, ctx.self_pid()).expect("announce");
        let _ = ctx.recv::<Atom>().await;
        tokio::select! {
            _ = ctx.apply::<_, OwnedTerm>(MIXED, "recv_then_reply", &[60_000_i64]) => "applied",
            () = until(&running) => "abandoned",
        }
    }));
    assert!(
        matches!(outcome, Ok("abandoned") | Err(_)),
        "the body abandoned its apply: {outcome:?}"
    );
    assert_eq!(down.recv_timeout(TIMEOUT).expect("DOWN"), "killed");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "tokio")]
fn an_apply_dropped_before_it_starts_never_runs() {
    let vm = boot();
    let (tx, rx) = mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let put = [atom("applied"), atom("yes")];
            tokio::select! {
                biased;
                _ = ctx.apply::<_, OwnedTerm>("erlang", "put", &put) => {
                    panic!("the ready branch wins");
                }
                () = std::future::ready(()) => {}
            }
            // Same-pid applies run in FIFO order: once this `get` executes,
            // a started `put` would already have stored the key. The dropped
            // one never did, so the key reads as `undefined`.
            let stored: Atom = ctx
                .apply("erlang", "get", &[atom("applied")])
                .await
                .expect("get");
            let _ = tx.send(stored);
            let _ = ctx.recv::<OwnedTerm>().await;
            Ok(())
        }))
        .expect("process starts");
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("reports"),
        atom("undefined"),
        "the dropped put never stored the key"
    );
    assert!(process.is_alive(), "nothing ran that needs undoing");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Each apply future owns its request: one dropped from the middle of the
/// queue takes only its own with it, and the rest get their own results.
#[test]
#[cfg(feature = "tokio")]
fn concurrent_applies_each_get_their_own_result() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let vm = boot();
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let mut first = Box::pin(ctx.apply::<_, i64>("erlang", "abs", &[-1_i64]));
            let put = [atom("applied"), atom("yes")];
            let mut dropped = Some(Box::pin(ctx.apply::<_, OwnedTerm>("erlang", "put", &put)));
            let mut last = Box::pin(ctx.apply::<_, i64>("erlang", "abs", &[-3_i64]));
            poll_fn(|cx| {
                assert!(first.as_mut().poll(cx).is_pending());
                assert!(dropped.as_mut().unwrap().as_mut().poll(cx).is_pending());
                assert!(last.as_mut().poll(cx).is_pending());
                dropped = None;
                Poll::Ready(())
            })
            .await;
            let (last, first) = tokio::join!(last, first);
            let key = [atom("applied")];
            let stored = ctx.apply::<_, Atom>("erlang", "get", &key).await;
            let _ = tx.send((first.ok(), last.ok(), stored.ok()));
            Ok(())
        }))
        .expect("process starts");
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("reports"),
        (Some(1), Some(3), Some(atom("undefined")))
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "tokio")]
fn a_caught_apply_does_not_catch_a_max_heap_kill() {
    let vm = boot();
    let (tx, rx) = mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>().await;
            ctx.apply::<_, OwnedTerm>(
                "erlang",
                "process_flag",
                &[
                    OwnedTerm::from_atom(atom("max_heap_size")),
                    OwnedTerm::from_i64(2_000),
                ],
            )
            .await
            .expect("set max_heap_size");
            let grown = ctx
                .apply_caught::<_, Vec<i64>>("lists", "seq", &[1_i64, 100_000])
                .await;
            let _ = tx.send(format!("resumed with {:?}", grown.map(|list| list.len())));
            Ok(())
        }))
        .expect("process starts");
    let reason = down_reason_after(vm.node(), &process, atom("go"));
    // OTP: a `max_heap_size` kill is untrappable and exits with `killed`.
    assert_eq!(reason, "killed");
    assert!(rx.try_recv().is_err(), "the body never resumed");
    let _ = vm.stop_blocking();
}

/// Monitors `process`, sends it `message`, and returns its `DOWN` reason.
#[cfg(feature = "tokio")]
fn down_reason_after(node: &Node, process: &ProcessHandle, message: Atom) -> String {
    let target = process.pid().clone();
    caller()
        .block_on(node.with_process(async |ctx| {
            ctx.monitor(&target).expect("monitor");
            ctx.send(&target, message).expect("send");
            match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Down { reason, .. }) => {
                    reason.as_atom().expect("atom reason").as_str().to_owned()
                }
                other => panic!("expected the DOWN, got {other:?}"),
            }
        }))
        .expect("watcher body")
}

#[cfg(all(feature = "fiber", feature = "tokio"))]
struct OwnerDown(Arc<AtomicUsize>);

#[cfg(all(feature = "fiber", feature = "tokio"))]
static OWNER_DOWN_LIVE: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(feature = "fiber", feature = "tokio"))]
impl NifResource for OwnerDown {
    const RESOURCE_NAME: &'static str = "same_pid_apply_lifecycle::owner_down";

    fn live_count() -> &'static AtomicUsize {
        &OWNER_DOWN_LIVE
    }
}

#[cfg(all(feature = "fiber", feature = "tokio"))]
impl CoreOnOwnerDown for OwnerDown {
    fn on_owner_down(&self, _owner: Pid) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
#[cfg(all(feature = "fiber", feature = "tokio"))]
fn a_vm_stop_during_an_apply_retires_each_home_once() {
    // async: the process's resource owner goes down once.
    let vm = boot();
    let downs = Arc::new(AtomicUsize::new(0));
    let (held_tx, held) = mpsc::channel();
    let owner_downs = Arc::clone(&downs);
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let resource = CoreResource::new_owned(OwnerDown(owner_downs), ctx.resource_owner())
                .expect("owned resource");
            let _ = held_tx.send(resource);
            ctx.ready();
            let _ = ctx
                .apply::<_, OwnedTerm>(MIXED, "recv_then_reply", &[60_000_i64])
                .await;
            panic!("the apply cannot return before the VM stops");
        }))
        .expect("async process starts");
    let resource = held.recv_timeout(TIMEOUT).expect("resource");
    wait_until_runs(vm.node(), &process.pid(), MIXED, "recv_then_reply");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(count(&downs), 1, "the owner went down once");
    drop(resource);

    // thread: the waiting apply returns an error to the thread.
    let vm = boot();
    let (returned_tx, returned) = mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let applied = ctx.apply::<_, OwnedTerm>(MIXED, "recv_then_reply", &[60_000_i64]);
            let _ = returned_tx.send(applied.is_err());
            Ok(())
        }))
        .expect("thread process starts");
    wait_until_runs(vm.node(), &process.pid(), MIXED, "recv_then_reply");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert!(returned.recv_timeout(TIMEOUT).expect("the thread returns"));

    // fiber: its captured state drops once, on the thread it ran on.
    let vm = boot();
    let (dropped_tx, dropped) = mpsc::channel::<(ThreadId, ThreadId)>();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _state = OnDrop(std::thread::current().id(), dropped_tx);
            let _ = fiber.apply::<_, OwnedTerm>(MIXED, "recv_then_reply", &[60_000_i64]);
            panic!("the apply cannot return before the VM stops");
        }))
        .expect("fiber starts");
    wait_until_runs(vm.node(), &process.pid(), MIXED, "recv_then_reply");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    let (ran_on, dropped_on) = dropped.recv_timeout(TIMEOUT).expect("the state drops");
    assert_eq!(ran_on, dropped_on);
    assert!(
        matches!(dropped.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
        "the state dropped once"
    );
}

#[test]
#[cfg(all(feature = "fiber", feature = "tokio"))]
fn a_fiber_that_panics_after_an_apply_retires_on_its_thread() {
    let vm = boot();
    let node = vm.node().clone();
    let (dropped_tx, dropped) = mpsc::channel::<(ThreadId, ThreadId)>();
    // The apply parks the fiber, which reports it ready.
    let fiber = node
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _state = OnDrop(std::thread::current().id(), dropped_tx);
            let me = fiber
                .apply::<_, Pid>("erlang", "self", &[] as &[Atom])
                .expect("self/0");
            assert_eq!(me, fiber.self_pid());
            let _ = fiber.recv::<OwnedTerm>();
            panic!("the fiber fails after its apply returned");
        }))
        .expect("fiber starts");
    let target = fiber.pid();
    let reason = caller()
        .block_on(node.with_process(async |ctx| {
            ctx.monitor(&target).expect("monitor");
            ctx.send(&target, atom("go")).expect("go");
            match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Down { reason, .. }) => reason,
                other => panic!("expected the DOWN, got {other:?}"),
            }
        }))
        .expect("watcher body");
    let (tag, _message) = reason
        .decode::<(Atom, String)>()
        .expect("{rust_panic, Message}");
    assert_eq!(tag, atom("rust_panic"));
    let (ran_on, dropped_on) = dropped.recv_timeout(TIMEOUT).expect("the state drops");
    assert_eq!(ran_on, dropped_on);
    assert!(
        matches!(dropped.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
        "the state dropped once"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Reports the thread that created it and the thread that drops it.
#[cfg(all(feature = "fiber", feature = "tokio"))]
struct OnDrop(ThreadId, mpsc::Sender<(ThreadId, ThreadId)>);

#[cfg(all(feature = "fiber", feature = "tokio"))]
impl Drop for OnDrop {
    fn drop(&mut self) {
        let _ = self.1.send((self.0, std::thread::current().id()));
    }
}

/// A request that is a bare atom.
macro_rules! atom_request {
    ($name:ident, $atom:literal, $reply:ty) => {
        struct $name;

        impl BeamEncode for $name {
            fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                atom($atom).encode_beam(sink)
            }
        }

        impl<'a> BeamDecode<'a> for $name {
            fn decode_beam<'turn>(
                dec: &TurnDecoder<'a, 'turn>,
                word: dreamvm_core_word::BrandWord<'turn>,
            ) -> Result<Self, CoreDecodeError> {
                match Atom::decode_beam(dec, word)? {
                    name if name.as_str() == $atom => Ok(Self),
                    _ => Err(CoreDecodeError::WrongType {
                        expected: $atom,
                        actual: "atom",
                    }),
                }
            }
        }

        impl Request for $name {
            type Reply = $reply;
        }
    };
}

atom_request!(Wait, "wait", i64);
atom_request!(Grow, "grow", i64);
atom_request!(Resumed, "resumed", i64);

#[dreamvm_nif::beam_module("convergence_apply_mailbox")]
mod mailbox {
    /// Receives `{Tag, Value}` and returns `Value`.
    #[import(process)]
    pub fn take_wait(tag: Atom) -> i64;
}

#[dreamvm_nif::beam_module("erlang")]
mod erlang {
    #[import(process)]
    pub fn process_flag(flag: Atom, value: i64) -> OwnedTerm;
}

#[dreamvm_nif::beam_module("lists")]
mod lists {
    #[import(process)]
    pub fn seq(from: i64, to: i64) -> Vec<i64>;
}

/// What a service and its continuations went through.
#[derive(Clone, Default)]
struct Witness {
    state_drops: Arc<AtomicUsize>,
    resume_drops: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
    terminates: Arc<AtomicUsize>,
}

impl Witness {
    fn service(&self) -> ServiceSpec {
        let witness = self.clone();
        ServiceSpec::typed(move || Suspender {
            _state: DropCount(Arc::clone(&witness.state_drops)),
            witness: witness.clone(),
            resumed: 0,
        })
    }

    /// `(state drops, resume drops, resumes, terminates)`.
    fn counts(&self) -> (usize, usize, usize, usize) {
        (
            count(&self.state_drops),
            count(&self.resume_drops),
            count(&self.resumes),
            count(&self.terminates),
        )
    }

    /// A resume callback's capture, counted when it drops.
    fn capture(&self) -> (DropCount, Arc<AtomicUsize>) {
        (
            DropCount(Arc::clone(&self.resume_drops)),
            Arc::clone(&self.resumes),
        )
    }
}

/// A typed service whose calls suspend in same-pid imports.
struct Suspender {
    _state: DropCount,
    witness: Witness,
    resumed: i64,
}

impl TypedGenServer for Suspender {
    type Calls = dreamvm_host_runtime::calls![Wait, Grow, Resumed];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, _context: &mut ServiceContext<'_>) {
        self.witness.terminates.fetch_add(1, Ordering::SeqCst);
    }
}

impl HandleCall<Wait> for Suspender {
    /// Waits in BEAM for `{release, Value}` and replies `Value`.
    fn handle_call(&mut self, _: Wait, ctx: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        let (capture, resumes) = self.witness.capture();
        let wait = mailbox::take_wait_prepare(ctx, atom("release")).expect("prepare");
        TypedCallReply::import(
            wait,
            move |state: &mut Self, value: Result<i64, ImportError>, _| {
                drop(capture);
                resumes.fetch_add(1, Ordering::SeqCst);
                state.resumed += 1;
                TypedCallReply::Reply(value.expect("take_wait returns the value"))
            },
        )
    }
}

impl HandleCall<Grow> for Suspender {
    /// Caps the heap at 2000 words, then builds a list that outgrows it.
    fn handle_call(&mut self, _: Grow, ctx: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        let (capture, resumes) = self.witness.capture();
        let cap = erlang::process_flag_prepare(ctx, atom("max_heap_size"), 2_000).expect("prepare");
        TypedCallReply::import(
            cap,
            move |_: &mut Self, capped: Result<OwnedTerm, ImportError>, ctx| {
                capped.expect("max_heap_size is set");
                let grow = lists::seq_prepare(ctx, 1, 100_000).expect("prepare");
                TypedCallReply::import(
                    grow,
                    move |_: &mut Self, list: Result<Vec<i64>, ImportError>, _| {
                        drop(capture);
                        resumes.fetch_add(1, Ordering::SeqCst);
                        TypedCallReply::Reply(list.map_or(-1, |list| list.len() as i64))
                    },
                )
            },
        )
    }
}

impl HandleCall<Resumed> for Suspender {
    fn handle_call(&mut self, _: Resumed, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(self.resumed)
    }
}

/// Calls `Wait` on a helper thread and returns once the service waits in BEAM.
fn suspended_call(
    node: &Node,
    service: &ProcessHandle,
    timeout: Duration,
) -> std::thread::JoinHandle<Result<i64, CallError>> {
    let calling = service.clone();
    let call = std::thread::spawn(move || calling.call_blocking(Wait, timeout));
    wait_until_runs(node, &service.pid(), MAILBOX, "take_wait");
    call
}

fn wait_for(counter: &AtomicUsize, expected: usize) {
    let deadline = Instant::now() + TIMEOUT;
    while count(counter) < expected {
        assert!(
            Instant::now() < deadline,
            "count stayed at {}",
            count(counter)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn killing_a_service_mid_apply_runs_neither_resume_nor_terminate() {
    let vm = boot();
    let witness = Witness::default();
    let service = vm
        .node()
        .spawn_service_blocking(witness.service())
        .expect("service starts");
    let call = suspended_call(vm.node(), &service, TIMEOUT);
    assert!(service.exit("kill"));
    match call.join().expect("caller") {
        Err(CallError::ServerDown(reason)) => assert_eq!(reason.as_atom(), Some(atom("killed"))),
        other => panic!("the caller sees the kill, got {other:?}"),
    }
    wait_for(&witness.state_drops, 1);
    assert_eq!(witness.counts(), (1, 1, 0, 0));
    let _ = vm.stop_blocking();
}

#[test]
fn a_max_heap_kill_mid_apply_ends_the_service_without_resuming_it() {
    let vm = boot();
    let witness = Witness::default();
    let service = vm
        .node()
        .spawn_service_blocking(witness.service())
        .expect("service starts");
    match service.call_blocking(Grow, TIMEOUT) {
        Err(CallError::ServerDown(reason)) => assert_eq!(reason.as_atom(), Some(atom("killed"))),
        other => panic!("OTP kills the process with `killed`, got {other:?}"),
    }
    wait_for(&witness.state_drops, 1);
    assert_eq!(witness.counts(), (1, 1, 0, 0));
    let _ = vm.stop_blocking();
}

#[test]
fn a_vm_stop_retires_a_suspended_service_once() {
    let vm = boot();
    let witness = Witness::default();
    let service = vm
        .node()
        .spawn_service_blocking(witness.service())
        .expect("service starts");
    let call = suspended_call(vm.node(), &service, TIMEOUT);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert!(call.join().expect("caller").is_err());
    assert_eq!(witness.counts(), (1, 1, 0, 0));
}

#[test]
fn a_caller_timeout_leaves_the_service_apply_running() {
    let vm = boot();
    let witness = Witness::default();
    let service = vm
        .node()
        .spawn_service_blocking(witness.service())
        .expect("service starts");
    let call = suspended_call(vm.node(), &service, Duration::from_millis(100));
    assert!(matches!(
        call.join().expect("caller"),
        Err(CallError::Timeout)
    ));
    // The suspended apply still finishes; its late reply goes nowhere.
    service
        .send_blocking((atom("release"), 7_i64))
        .expect("release");
    assert_eq!(service.call_blocking(Resumed, TIMEOUT).expect("call"), 1);
    assert_eq!(witness.counts(), (0, 1, 1, 0));
    let _ = vm.stop_blocking();
}

/// A raw service that answers `wait` from a same-pid import.
#[cfg(feature = "tokio")]
struct RawSuspender;

#[cfg(feature = "tokio")]
impl raw_gen_server::GenServer for RawSuspender {
    type State = ();

    fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }

    fn handle_call(
        state: (),
        call: raw_gen_server::Call,
        context: &mut raw_gen_server::Context<'_>,
    ) -> raw_gen_server::CallReply<()> {
        let wait = mailbox::take_wait_prepare(context, atom("release")).expect("prepare");
        raw_gen_server::CallReply::import(state, wait, move |state, value, _| {
            let value = value.expect("take_wait returns the value");
            call.reply(
                EtfTerm::Integer(i32::try_from(value).expect("small")),
                state,
            )
        })
    }

    fn handle_cast(
        state: (),
        _message: EtfTerm,
        _context: &mut raw_gen_server::Context<'_>,
    ) -> raw_gen_server::Action<()> {
        raw_gen_server::Action::Continue { state }
    }

    fn handle_info(
        state: (),
        _message: EtfTerm,
        _context: &mut raw_gen_server::Context<'_>,
    ) -> raw_gen_server::Action<()> {
        raw_gen_server::Action::Continue { state }
    }
}

#[test]
#[cfg(feature = "tokio")]
fn a_raw_call_keeps_its_exact_reply_tag_across_an_import() {
    let vm = boot();
    let node = vm.node().clone();
    let service = node
        .spawn_service_blocking(ServiceSpec::gen_server::<RawSuspender>(EtfTerm::Nil))
        .expect("raw service starts");

    // A `gen_server:call` through its `[alias | Ref]` tag.
    let call = suspended_call(&node, &service, TIMEOUT);
    service
        .send_blocking((atom("release"), 5_i64))
        .expect("release");
    assert_eq!(call.join().expect("caller").expect("reply"), 5);

    // A hand-built call with a tag that is neither a reference nor an alias:
    // `gen:reply/2` sends `{Tag, Reply}` to the caller's pid.
    let target = service.pid().clone();
    let reply = caller()
        .block_on(node.with_process(async |ctx| {
            let me = ctx.self_pid();
            let request = (atom("$gen_call"), (me, (atom("tag"), 42_i64)), atom("wait"));
            ctx.send(&target, request).expect("call");
            ctx.send(&target, (atom("release"), 9_i64))
                .expect("release");
            ctx.recv_timeout::<((Atom, i64), i64)>(TIMEOUT).await
        }))
        .expect("caller body");
    match reply {
        Ok(Delivery::Info(reply)) => assert_eq!(reply, ((atom("tag"), 42), 9)),
        other => panic!("expected {{Tag, Reply}}, got {other:?}"),
    }
    let _ = vm.stop_blocking();
}

#[test]
#[cfg(feature = "tokio")]
fn overlapping_same_pid_applies_queue_and_return_distinct_results() {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .schedulers(2)
            .with_beam_bytes(include_bytes!("../../fixtures/dreamvm_native_apply.beam").to_vec()),
    )
    .expect("VM boots");
    let node = vm.node();
    let (r1, r2) = caller()
        .block_on(node.with_process(async |ctx| {
            let f1 = ctx.apply_caught::<i64, i64>("erlang", "+", &[10, 20]);
            let f2 = ctx.apply_caught::<i64, i64>("erlang", "*", &[6, 7]);
            tokio::join!(f1, f2)
        }))
        .expect("with_process completes");
    assert_eq!(r1.expect("first apply"), 30);
    assert_eq!(r2.expect("second apply"), 42);
    let _ = vm.stop_blocking();
}
