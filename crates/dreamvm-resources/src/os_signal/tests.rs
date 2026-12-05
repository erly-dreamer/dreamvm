use super::*;

/// The claim is process-wide, so tests that claim it run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn set_signal_names_follow_otp() {
    // OTP's `signalterm_to_signum` (erts/emulator/sys/unix/sys.c) omits
    // `sigint` and defines `siginfo` only where the system has SIGINFO.
    assert_eq!(
        OsSignal::from_set_signal_name("sigusr1"),
        Some(OsSignal::Usr1)
    );
    assert_eq!(
        OsSignal::from_set_signal_name("sigstop"),
        Some(OsSignal::Stop)
    );
    assert_eq!(OsSignal::from_set_signal_name("sigint"), None);
    assert_eq!(OsSignal::from_set_signal_name("sigkill"), None);
    assert_eq!(
        OsSignal::from_set_signal_name("siginfo").is_some(),
        OsSignal::Info.exists()
    );
    for signal in ALL_SIGNALS {
        assert_eq!(
            signal.index(),
            ALL_SIGNALS.iter().position(|s| *s == signal).unwrap()
        );
    }
}

#[test]
fn a_second_claim_fails_until_the_first_owner_drops() {
    let _serial = serial();
    let first = claim(|_| {}).expect("first claim");
    assert!(matches!(claim(|_| {}), Err(ClaimError::AlreadyOwned)));
    drop(first);
    drop(claim(|_| {}).expect("claim after release"));
}

#[test]
fn set_signal_needs_a_bound_owner() {
    let _serial = serial();
    assert!(matches!(
        set_signal(OsSignal::Usr2, Disposition::Ignore),
        Err(SetError::NotOwner)
    ));
    let owner = claim(|_| {}).expect("claim");
    with_thread_scope(Some(owner.scope()), || {
        set_signal(OsSignal::Usr2, Disposition::Ignore).expect("bound owner sets");
    });
    assert_eq!(owner.disposition(OsSignal::Usr2), Disposition::Ignore);
    assert!(matches!(
        set_signal(OsSignal::Usr2, Disposition::Default),
        Err(SetError::NotOwner)
    ));
    let scope = owner.scope();
    drop(owner);
    with_thread_scope(Some(scope), || {
        assert!(matches!(
            set_signal(OsSignal::Usr2, Disposition::Default),
            Err(SetError::NotOwner)
        ));
    });
}

#[cfg(unix)]
#[test]
fn dispatch_snapshots_disposition_and_traps_atomically() {
    use std::sync::mpsc;

    let _serial = serial();
    let (late_tx, late_rx) = mpsc::channel();
    let late_tx = Arc::new(Mutex::new(late_tx));
    let late_trap_slot: Arc<Mutex<Option<SignalTrap>>> = Arc::new(Mutex::new(None));
    let owner_cell: Arc<Mutex<Option<Weak<OsSignalOwner>>>> = Arc::new(Mutex::new(None));

    let owner_cell_deliver = Arc::clone(&owner_cell);
    let late_trap_deliver = Arc::clone(&late_trap_slot);
    let late_tx_deliver = Arc::clone(&late_tx);
    let owner = Arc::new(
        claim(move |signal| {
            // Mid-delivery, switch from Handle to Ignore and install a new trap
            // through the public API. The newly installed trap must not be
            // invoked with the pre-change `Handle` disposition.
            if let Some(live_owner) = owner_cell_deliver
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(Weak::upgrade)
            {
                let _ = live_owner.set_disposition(signal, Disposition::Ignore);
                let tx = Arc::clone(&late_tx_deliver);
                if let Ok(trap) = live_owner.trap(signal, move |sig, disp| {
                    let _ = tx
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send((sig, disp));
                }) {
                    *late_trap_deliver
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(trap);
                }
            }
        })
        .expect("claim"),
    );
    *owner_cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(&owner));
    owner
        .set_disposition(OsSignal::Usr1, Disposition::Handle)
        .expect("handle");

    owner.owner.dispatch(OsSignal::Usr1);
    assert!(
        late_rx.try_recv().is_err(),
        "a trap installed mid-delivery must not observe the earlier disposition"
    );

    // On a subsequent dispatch, the trap observes the current `Ignore` disposition.
    owner.owner.dispatch(OsSignal::Usr1);
    assert_eq!(
        late_rx.try_recv(),
        Ok((OsSignal::Usr1, Disposition::Ignore))
    );

    late_trap_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    owner
        .set_disposition(OsSignal::Usr1, Disposition::Ignore)
        .expect("ignore");
}

#[cfg(unix)]
#[test]
fn dispatch_isolates_delivery_and_each_observer_including_panicking_payload_drop() {
    use std::sync::mpsc;

    struct InnerPayload;
    impl Drop for InnerPayload {
        fn drop(&mut self) {
            panic!("inner observer panic payload boom");
        }
    }
    struct OuterPayload;
    impl Drop for OuterPayload {
        fn drop(&mut self) {
            std::panic::panic_any(InnerPayload);
        }
    }

    let _serial = serial();
    let owner = claim(|_| {
        std::panic::panic_any(OuterPayload);
    })
    .expect("claim");
    owner
        .set_disposition(OsSignal::Usr1, Disposition::Handle)
        .expect("handle");

    let _trap_panic = owner
        .trap(OsSignal::Usr1, |_, _| {
            std::panic::panic_any(OuterPayload);
        })
        .expect("panicking trap");

    let (seen_tx, seen_rx) = mpsc::channel();
    let seen_tx = Mutex::new(seen_tx);
    let _trap_ok = owner
        .trap(OsSignal::Usr1, move |sig, disp| {
            let _ = seen_tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send((sig, disp));
        })
        .expect("healthy trap");

    owner.owner.dispatch(OsSignal::Usr1);
    assert_eq!(
        seen_rx.try_recv(),
        Ok((OsSignal::Usr1, Disposition::Handle)),
        "a delivery or observer panic (even with panicking payload Drop) must not skip later observers"
    );
    owner
        .set_disposition(OsSignal::Usr1, Disposition::Ignore)
        .expect("ignore");
}

#[cfg(unix)]
#[test]
fn dropping_trap_whose_destructor_calls_claim_does_not_deadlock() {
    use std::sync::mpsc;
    use std::time::Duration;

    let _serial = serial();
    let owner = claim(|_| {}).expect("claim");
    let (done_tx, done_rx) = mpsc::channel();

    struct CallsClaimOnDrop(mpsc::Sender<bool>);
    impl Drop for CallsClaimOnDrop {
        fn drop(&mut self) {
            let already_owned = matches!(claim(|_| {}), Err(ClaimError::AlreadyOwned));
            let _ = self.0.send(already_owned);
        }
    }

    let guard = CallsClaimOnDrop(done_tx);
    let trap = owner
        .trap(OsSignal::Usr1, move |_, _| {
            let _ = &guard;
        })
        .expect("trap");

    let handle = std::thread::spawn(move || drop(trap));
    let already_owned = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("trap destructor calling claim must not deadlock under OWNER");
    handle.join().expect("drop thread joined");
    assert!(already_owned);

    owner
        .set_disposition(OsSignal::Usr1, Disposition::Ignore)
        .expect("ignore");
}

#[cfg(unix)]
mod unix_delivery {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(200);

    #[test]
    fn handle_delivers_ignore_drops_and_traps_observe() {
        let _serial = serial();
        let (delivered, deliveries) = mpsc::channel();
        let delivered = Mutex::new(delivered);
        let owner = claim(move |signal| {
            let _ = delivered.lock().unwrap().send(signal);
        })
        .expect("claim");

        owner
            .set_disposition(OsSignal::Usr1, Disposition::Handle)
            .expect("handle");
        signal_hook::low_level::raise(signal_hook::consts::SIGUSR1).expect("raise");
        assert_eq!(deliveries.recv_timeout(WAIT), Ok(OsSignal::Usr1));

        owner
            .set_disposition(OsSignal::Usr1, Disposition::Ignore)
            .expect("ignore");
        signal_hook::low_level::raise(signal_hook::consts::SIGUSR1).expect("raise");
        assert!(
            deliveries.recv_timeout(QUIET).is_err(),
            "ignored signal delivered"
        );

        let (observed, observations) = mpsc::channel();
        let observed = Mutex::new(observed);
        let trap = owner
            .trap(OsSignal::Usr1, move |signal, disposition| {
                let _ = observed.lock().unwrap().send((signal, disposition));
            })
            .expect("trap");
        signal_hook::low_level::raise(signal_hook::consts::SIGUSR1).expect("raise");
        assert_eq!(
            observations.recv_timeout(WAIT),
            Ok((OsSignal::Usr1, Disposition::Ignore))
        );
        assert!(
            deliveries.recv_timeout(QUIET).is_err(),
            "trap does not handle"
        );
        drop(trap);

        assert!(matches!(
            owner.trap(OsSignal::Stop, |_, _| {}),
            Err(SetError::Uncatchable(OsSignal::Stop))
        ));
        owner
            .set_disposition(OsSignal::Stop, Disposition::Handle)
            .expect("SIGSTOP accepts any disposition");
        // Before the owner drops: leave SIGUSR1 ignored so nothing raised
        // later in this process takes its terminating default action. The
        // owner's drop then restores the default disposition.
        owner
            .set_disposition(OsSignal::Usr1, Disposition::Ignore)
            .expect("ignore");
    }

    #[test]
    fn dispatcher_survives_a_panicking_delivery_callback() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BombPayload;
        impl Drop for BombPayload {
            fn drop(&mut self) {
                panic!("payload drop boom");
            }
        }

        let _serial = serial();
        let (delivered, deliveries) = mpsc::channel();
        let delivered = Mutex::new(delivered);
        let first = AtomicBool::new(true);
        let owner = claim(move |signal| {
            if signal == OsSignal::Usr2 && first.swap(false, Ordering::SeqCst) {
                std::panic::panic_any(BombPayload);
            }
            let _ = delivered.lock().unwrap().send(signal);
        })
        .expect("claim");
        owner
            .set_disposition(OsSignal::Usr2, Disposition::Handle)
            .expect("handle");

        let (observed_tx, observed_rx) = mpsc::channel();
        let observed_tx = Mutex::new(observed_tx);
        let _trap = owner
            .trap(OsSignal::Usr2, move |signal, disposition| {
                let _ = observed_tx.lock().unwrap().send((signal, disposition));
            })
            .expect("trap");

        // The first delivery unwinds inside the dispatcher thread (with a
        // panicking payload Drop): the trap observer must still run for that
        // signal event, and the loop must survive to dispatch later signals.
        signal_hook::low_level::raise(signal_hook::consts::SIGUSR2).expect("raise");
        assert_eq!(
            observed_rx.recv_timeout(WAIT),
            Ok((OsSignal::Usr2, Disposition::Handle)),
            "observer must still run when the delivery callback panics"
        );
        signal_hook::low_level::raise(signal_hook::consts::SIGUSR2).expect("raise");
        assert_eq!(
            deliveries.recv_timeout(WAIT),
            Ok(OsSignal::Usr2),
            "the delivery loop must survive a contained callback panic"
        );
        // Leave SIGUSR2 caught but dropped so nothing later in the process can
        // take its (terminating) default action.
        owner
            .set_disposition(OsSignal::Usr2, Disposition::Ignore)
            .expect("ignore");
    }

    const CHILD: &str = "DREAMVM_OS_SIGNAL_TEST_CHILD";

    /// `default` after `handle` and dropping the owner both return SIGUSR1 to
    /// its default action, which terminates the process.
    #[test]
    fn default_restores_termination() {
        use std::os::unix::process::ExitStatusExt;

        match std::env::var(CHILD).as_deref() {
            Ok("set_default") => {
                let owner = claim(|_| {}).expect("claim");
                owner
                    .set_disposition(OsSignal::Usr1, Disposition::Handle)
                    .expect("handle");
                owner
                    .set_disposition(OsSignal::Usr1, Disposition::Default)
                    .expect("default");
                let _ = signal_hook::low_level::raise(signal_hook::consts::SIGUSR1);
                std::thread::sleep(WAIT);
                std::process::exit(0);
            }
            Ok("drop_owner") => {
                let owner = claim(|_| {}).expect("claim");
                owner
                    .set_disposition(OsSignal::Usr1, Disposition::Ignore)
                    .expect("ignore");
                drop(owner);
                let _ = signal_hook::low_level::raise(signal_hook::consts::SIGUSR1);
                std::thread::sleep(WAIT);
                std::process::exit(0);
            }
            _ => {}
        }
        for mode in ["set_default", "drop_owner"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "os_signal::tests::unix_delivery::default_restores_termination",
                    "--nocapture",
                ])
                .env(CHILD, mode)
                .status()
                .expect("spawn child");
            assert_eq!(
                status.signal(),
                Some(signal_hook::consts::SIGUSR1),
                "{mode}: expected death by SIGUSR1, got {status:?}"
            );
        }
    }
}
