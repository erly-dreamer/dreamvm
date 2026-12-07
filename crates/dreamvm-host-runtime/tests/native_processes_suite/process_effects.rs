//! Rust process contexts link, monitor, signal, and time like `erlang` BIFs.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    Delivery, DownObject, NoMessage, Node, ProcessEffectError, ProcessExit, ProcessHandle,
    ProcessMonitor, ProcessSpec, ServiceContext, ServiceSpec, ShutdownOutcome, ThreadCtx,
    TryRecvError, TypedAction, TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid, Ref};

const TIMEOUT: Duration = Duration::from_secs(5);

/// A process that lives until it is killed or told to stop.
fn idle(node: &Node) -> ProcessHandle {
    node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        while let Some(delivery) = ctx.recv::<OwnedTerm>() {
            if matches!(delivery, Delivery::Info(ref t) if t.as_atom() == Some(atom("stop"))) {
                break;
            }
        }
        Ok(())
    }))
    .expect("idle process starts")
}

/// A process that links to `peer`, then idles.
fn linked_to(node: &Node, peer: Pid) -> Pid {
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.link(&peer).expect("peer is alive");
        ctx.ready();
        while ctx.recv::<OwnedTerm>().is_some() {}
        Ok(())
    }))
    .expect("linked process starts")
    .pid()
    .clone()
}

/// The next `DOWN`: its reference, object, and reason atom.
fn next_down(ctx: &mut ThreadCtx<'_, '_>) -> (Ref, Pid, String) {
    match ctx
        .recv_timeout::<OwnedTerm>(TIMEOUT)
        .expect("DOWN arrives")
    {
        Delivery::Down {
            mref,
            object: DownObject::Pid(pid),
            reason,
            ..
        } => {
            let reason = reason.as_atom().expect("atom reason").as_str().to_owned();
            (mref, pid, reason)
        }
        other => panic!("expected DOWN, got {other:?}"),
    }
}

#[test]
fn thread_context_links_monitors_exits_and_times() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let gone = idle(node);
    gone.send_blocking(atom("stop")).expect("stop sent");
    while gone.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let dead = gone.pid();
    let victim = idle(node).pid();
    let peer = idle(node).pid();
    let partner = linked_to(node, peer.clone());

    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let result = (|| -> Result<(), String> {
            // link/1 to a gone process raises noproc in a non-trapping caller.
            let err = ctx.link(&dead).unwrap_err();
            if !matches!(err, ProcessEffectError::NoProcess { ref pid } if pid == &dead) {
                return Err(format!("link to a gone pid: {err:?}"));
            }

            // A monitor of a gone process gets an immediate noproc DOWN.
            let gone = ctx.monitor(&dead).map_err(|e| e.to_string())?;
            let (mref, object, reason) = next_down(&mut ctx);
            if (&mref, &object, reason.as_str()) != (gone.reference(), &dead, "noproc") {
                return Err(format!("gone monitor: {mref:?} {object} {reason}"));
            }

            // exit/2 kills an untrapping victim; the DOWN carries the reason.
            let watch = ctx.monitor(&victim).map_err(|e| e.to_string())?;
            ctx.exit(&victim, "boom").map_err(|e| e.to_string())?;
            let (mref, _, reason) = next_down(&mut ctx);
            if (&mref, reason.as_str()) != (watch.reference(), "boom") {
                return Err(format!("victim DOWN: {mref:?} {reason}"));
            }

            // A linked partner dies with its peer's exit reason.
            let watch = ctx.monitor(&partner).map_err(|e| e.to_string())?;
            ctx.exit(&peer, "crash").map_err(|e| e.to_string())?;
            let (mref, _, reason) = next_down(&mut ctx);
            if (&mref, reason.as_str()) != (watch.reference(), "crash") {
                return Err(format!("partner DOWN: {mref:?} {reason}"));
            }

            // start_timer delivers {timeout, Ref, Msg}; cancel_timer stops a pending one.
            let me = ctx.self_pid();
            let pending = ctx
                .send_after(me.clone(), atom("late"), Duration::from_secs(60))
                .map_err(|e| e.to_string())?;
            let left = ctx.read_timer(&pending).map_err(|e| e.to_string())?;
            if !left.is_some_and(|d| d > Duration::from_secs(50)) {
                return Err(format!("read_timer: {left:?}"));
            }
            let timer = ctx
                .start_timer(me, atom("tick"), Duration::from_millis(5))
                .map_err(|e| e.to_string())?;
            match ctx.recv_timeout::<(OwnedTerm, Ref, OwnedTerm)>(TIMEOUT) {
                Ok(Delivery::Info((tag, r, msg)))
                    if tag.as_atom() == Some(atom("timeout"))
                        && r == timer
                        && msg.as_atom() == Some(atom("tick")) => {}
                other => return Err(format!("timer message: {other:?}")),
            }
            if ctx
                .cancel_timer(&pending)
                .map_err(|e| e.to_string())?
                .is_none()
            {
                return Err("cancel_timer found no pending timer".to_owned());
            }
            if ctx
                .read_timer(&pending)
                .map_err(|e| e.to_string())?
                .is_some()
            {
                return Err("a cancelled timer is still pending".to_owned());
            }
            Ok(())
        })();
        let _ = tx.send(result);
        Ok::<(), ProcessExit>(())
    }))
    .expect("driver starts");

    rx.recv_timeout(Duration::from_secs(20))
        .expect("driver reports")
        .expect("effects behave like OTP");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn trapping_async_context_gets_an_exit_message_for_a_gone_linkee() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let gone = idle(node);
    gone.send_blocking(atom("stop")).expect("stop sent");
    while gone.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let dead = gone.pid();

    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let linked = ctx.link(&dead).map_err(|e| e.to_string());
            let exit = match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Exit { pid, reason, .. }) => Ok((pid, reason.as_atom())),
                other => Err(format!("expected EXIT, got {other:?}")),
            };
            let _ = tx.send((linked, exit));
            Ok(())
        })
        .trap_exit(true),
    )
    .expect("async process starts");

    let (linked, exit) = rx.recv_timeout(TIMEOUT * 3).expect("async process reports");
    linked.expect("a trapping caller links to a gone pid");
    assert_eq!(
        exit.expect("EXIT message"),
        (gone.pid(), Some(atom("noproc")))
    );
    drop(gone);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A pid of this node's earlier incarnation names no live process, even though
/// its id and serial match a live one, and the answer does not need
/// distribution.
#[test]
fn earlier_local_incarnation_is_a_dead_process_without_distribution() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let live = idle(node);
    let live_pid = live.pid();
    let stale = Pid::new(
        live_pid.node().clone(),
        live_pid.id(),
        live_pid.serial(),
        live_pid.creation().wrapping_add(1),
    );

    let (tx, rx) = mpsc::channel();
    let probe = stale.clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let result = (|| -> Result<(), String> {
            let err = ctx.link(&probe).unwrap_err();
            if !matches!(err, ProcessEffectError::NoProcess { ref pid } if pid == &probe) {
                return Err(format!("link to a stale pid: {err:?}"));
            }
            ctx.unlink(&probe).map_err(|e| e.to_string())?;
            ctx.exit(&probe, "boom").map_err(|e| e.to_string())?;
            let watch = ctx.monitor(&probe).map_err(|e| e.to_string())?;
            let (mref, object, reason) = next_down(&mut ctx);
            if (&mref, &object, reason.as_str()) != (watch.reference(), &probe, "noproc") {
                return Err(format!("stale monitor: {mref:?} {object} {reason}"));
            }
            Ok(())
        })();
        let _ = tx.send(result);
        Ok::<(), ProcessExit>(())
    }))
    .expect("driver starts");
    rx.recv_timeout(Duration::from_secs(20))
        .expect("driver reports")
        .expect("a stale pid is a dead process");
    assert!(
        live.is_alive(),
        "exit/2 to a stale pid must not reach the live process"
    );

    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let linked = ctx.link(&stale).map_err(|e| e.to_string());
            let exit = match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Exit { pid, reason, .. }) => Ok((pid, reason.as_atom())),
                other => Err(format!("expected EXIT, got {other:?}")),
            };
            let _ = tx.send((linked, exit, stale));
            Ok(())
        })
        .trap_exit(true),
    )
    .expect("async process starts");
    let (linked, exit, stale) = rx.recv_timeout(TIMEOUT * 3).expect("async process reports");
    linked.expect("a trapping caller links to a stale pid");
    assert_eq!(exit.expect("EXIT message"), (stale, Some(atom("noproc"))));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Monitors a pid, drops that monitor, and monitors it again, all in one
/// callback, then reports the `DOWN` notifications it receives.
struct StaleWatcher {
    downs: mpsc::Sender<(Ref, Pid, Atom)>,
    watched: Option<ProcessMonitor>,
}

impl TypedGenServer for StaleWatcher {
    type Calls = NoMessage;
    type Cast = Pid;
    type Info = (Atom, Ref, Atom, Pid, Atom);

    fn handle_cast(&mut self, pid: Pid, ctx: &mut ServiceContext<'_>) -> TypedAction<Self> {
        let dropped = ctx.monitor(&pid).expect("monitor");
        ctx.demonitor(&dropped).expect("demonitor");
        self.watched = Some(ctx.monitor(&pid).expect("monitor again"));
        TypedAction::Continue
    }

    fn handle_info(
        &mut self,
        (_down, reference, _process, pid, reason): (Atom, Ref, Atom, Pid, Atom),
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let kept = self.watched.as_ref().map(|m| m.reference().clone());
        assert_eq!(kept, Some(reference.clone()), "only the kept monitor fires");
        let _ = self.downs.send((reference, pid, reason));
        TypedAction::Continue
    }
}

/// `demonitor` of a monitor on a stale pid, in the callback that made it, drops
/// the `noproc` `DOWN` still in flight; a monitor kept still gets it.
#[test]
fn demonitor_cancels_the_in_flight_down_of_an_earlier_incarnation() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let live = idle(node);
    let live_pid = live.pid();
    let stale = Pid::new(
        live_pid.node().clone(),
        live_pid.id(),
        live_pid.serial(),
        live_pid.creation().wrapping_add(1),
    );

    let (downs, rx) = mpsc::channel();
    node.spawn_service_blocking(
        ServiceSpec::typed(move || StaleWatcher {
            downs: downs.clone(),
            watched: None,
        })
        .named("stale_watcher"),
    )
    .expect("service starts");
    node.cast_blocking(atom("stale_watcher"), stale.clone())
        .expect("cast");

    let (_, object, reason) = rx.recv_timeout(TIMEOUT).expect("the kept monitor fires");
    assert_eq!((&object, reason), (&stale, atom("noproc")));
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "the demonitored monitor's DOWN must not arrive"
    );
    drop(live);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn try_recv_reports_an_empty_mailbox_without_waiting() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let empty = ctx.try_recv::<OwnedTerm>().err();
        let me = ctx.self_pid();
        ctx.send(me, atom("ping")).expect("self send");
        let deadline = std::time::Instant::now() + TIMEOUT;
        let got = loop {
            match ctx.try_recv::<OwnedTerm>() {
                Err(TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                    std::thread::yield_now();
                }
                other => {
                    break other.map(
                        |d| matches!(d, Delivery::Info(t) if t.as_atom() == Some(atom("ping"))),
                    );
                }
            }
        };
        let _ = tx.send((empty, got));
        Ok(())
    }))
    .expect("process starts");
    let (empty, got) = rx.recv_timeout(TIMEOUT).expect("process reports");
    assert_eq!(empty, Some(TryRecvError::Empty));
    assert_eq!(got, Ok(true));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn references_past_the_first_reference_number_still_match_and_send() {
    // Every reference minted from here on has a first reference number past
    // OTP's 18-bit range and an id past 32 bits, as a long-running node does.
    dreamvm_core_word::advance_ref_id_past((1 << 32) + (1 << 18) + 1);
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();

    // A minted reference is a valid term to send.
    let made = node.make_ref().expect("reference");
    let sink = idle(node);
    sink.send_blocking((atom("ref"), made))
        .expect("a minted reference sends");

    // The DOWN for a monitor carries the reference the monitor returned.
    let gone = idle(node);
    gone.send_blocking(atom("stop")).expect("stop sent");
    while gone.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let dead = gone.pid().clone();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let monitor = ctx.monitor(&dead).expect("monitor");
        let (mref, _, reason) = next_down(&mut ctx);
        let _ = tx.send((mref == *monitor.reference(), reason));
        Ok(())
    }))
    .expect("monitoring process starts");
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("DOWN arrives"),
        (true, "noproc".to_owned())
    );
    sink.send_blocking(atom("stop")).expect("stop sent");
    let _ = vm.stop_blocking();
}
