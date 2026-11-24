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
        // Leave SIGUSR1 caught but dropped, so the test process survives the
        // owner's drop restoring defaults only if nothing raises it again.
        owner
            .set_disposition(OsSignal::Usr1, Disposition::Ignore)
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
