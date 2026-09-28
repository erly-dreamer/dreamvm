//! Persistent TLS acceptor liveness after a failed handshake.
//!
//! A server that loops `ssl:transport_accept/2` -> `ssl:handshake/2` must keep
//! accepting NEW connections after one client FAILS the handshake, and the
//! whole run must finish rather than pinning a scheduler thread afterwards.
//!
//! ## Shape
//!
//! The fixture listens with `{verify, verify_peer}, {fail_if_no_peer_cert,
//! true}` so a client presenting NO client cert is rejected at handshake time,
//! runs a PERSISTENT acceptor loop, and drives two no-cert clients in turn. The
//! observable: the acceptor processes BOTH connections (its second
//! `transport_accept` resumed). On a deaf listener the fixture returns
//! `error({listener_deaf, ...})` (or never returns at all within the cap).
//!
//! It drives the real [`Scheduler::run_entry`] loop rather than `BootExecutor`,
//! so both the trap-completion wake and `run_entry`'s own termination rule are
//! under test at once.
//!
//! ## The two seams this covers
//!
//! **Trap completion.** A blocking-I/O BIF (`ssl:transport_accept`,
//! `ssl:connect`) traps via `dreamvm_bif_inet::trap_io`, which spawns the I/O
//! work as a tokio task and parks the calling process `TrapWaiting`. The
//! producer stores its result and then pokes the socket-delivery waker
//! (`dreamvm_resources::native_trap::store_and_wake`), which fans out to every
//! scheduler's `socket_delivery_notify`; `do_park_until_next_timer` and
//! `do_park_for_io` both keep that notify armed unconditionally, so a trap that
//! resolves mid-park is noticed within one loop trip instead of waiting out a
//! multi-second `transport_accept` / `recv` deadline.
//!
//! **Run termination.** The acceptor loop is deliberately written the way a
//! naive one is: it loops on `{error, Reason}` instead of ending on `{error,
//! closed}` the way `ranch_acceptor:loop/4` does. Once the fixture closes the
//! listen socket, every further `transport_accept` answers `{error, closed}`
//! immediately, so the acceptor becomes a process that is runnable at every
//! slot boundary and never exits. `run_entry` used to keep driving after the
//! entry process had already exited, waiting for the run queue to empty, which
//! that acceptor guaranteed would never happen -- the entry's `ok` was computed
//! in about two seconds and then withheld while a scheduler thread spun at 100%
//! CPU. `run_entry` now returns at the entry's normal exit, which is where OTP
//! ends an equivalent run (`escript:run/2` in `lib/stdlib/src/escript.erl` is
//! `Module:main(Args), my_halt(0)`).
//!
//! ## OTP differential (ADR 0008)
//!
//! Verified against OTP 29.0.5: the equivalent `ssl:transport_accept` +
//! `ssl:handshake` loop survives the failed handshake and reports two accept
//! outcomes (VERDICT `listener_stayed_live`). DREAM must match.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
use dreamvm_sched::{Scheduler, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

fn lower_module(_sched: &Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"))
}

/// A self-signed leaf cert (with a `localhost` SAN) written to PEM files in
/// `dir`. The same cert doubles as the CA the server requires the client to
/// present against, so a no-client-cert connect is rejected at handshake.
fn mint_self_signed(dir: &Path) -> (PathBuf, PathBuf) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dream tls acceptor liveness probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");

    let cert_path = dir.join("tls_liveness.cert.pem");
    let key_path = dir.join("tls_liveness.key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert pem");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key pem");
    (cert_path, key_path)
}

/// A persistent TLS acceptor must keep accepting after a failed handshake.
///
/// Bounded by an outer wall-clock cap on a dedicated scheduler thread: a
/// regression parks the acceptor with no trap-completion wake, so the run loop
/// idles until the fixture's internal receive timers fire (seconds) -- the cap
/// turns that wedge into a test failure instead of a hung suite.
#[test]
fn tls_acceptor_survives_failed_handshake() {
    let pki_dir = tempfile::tempdir().expect("tempdir for tls liveness probe");
    let (cert_pem, key_pem) = mint_self_signed(pki_dir.path());

    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let handle = std::thread::spawn(move || {
        let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
        let module = lower_module(
            &sched,
            "tls_acceptor_failed_handshake_liveness",
            dreamvm_test_fixtures::fixture_bytes("tls_acceptor_failed_handshake_liveness"),
        );
        let module = sched
            .activate_portable_module(Arc::new(module))
            .expect("portable test module activates");

        // ssl:listen / connect spawn async trap tasks via Handle::try_current()
        // inside the BIF body; an entered multi-thread runtime drives them.
        //
        // worker_threads(2): the fixture drives exactly two TLS connections
        // (one failed handshake + one retry), so two tokio workers are enough
        // for the trap tasks. The default (host CPU count = 32) spawns 32
        // tokio worker threads, each competing for CPU under full-workspace
        // parallel load and starving the trap-completion path that this test
        // is waiting on. Capping at 2 reduces this test's thread footprint
        // from 33 to 3 (scheduler + 2 workers), giving each worker a larger
        // CPU share so the trap completions land within the fixture's
        // wall-clock budgets.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _guard = runtime.handle().enter();

        let run_fn = sched.atom_table().intern("run").expect("intern run");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let cert_arg = Term::binary(cert_pem.to_string_lossy().as_bytes().to_vec());
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let key_arg = Term::binary(key_pem.to_string_lossy().as_bytes().to_vec());

        #[cfg(feature = "term-heap-kernel-migration")]
        let entry_point = sched
            .prepare_selected_direct_entry(
                run_fn,
                &[
                    erly_etf::Term::Binary(cert_pem.to_string_lossy().as_bytes().to_vec()),
                    erly_etf::Term::Binary(key_pem.to_string_lossy().as_bytes().to_vec()),
                ],
            )
            .expect("TLS fixture paths prepare as selected arguments");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let entry_point = EntryPoint {
            function: run_fn,
            args: vec![cert_arg, key_arg],
        };

        let entry = sched.spawn_activated_module(module, entry_point, SpawnOpts::default());

        let result = match sched.run_entry(&entry) {
            Ok(_value) => Ok(()),
            Err(e) => Err(format!("{e:?}")),
        };
        let _ = tx.send(result);
    });

    // The fixture's internal receives are bounded (~30s collect, ~15s
    // accept/connect timers -- sized for full-workspace parallel load so the
    // wall-clock-based `receive after` budgets do not fire falsely under host
    // CPU contention); a healthy run completes in under a second. Cap the whole
    // thing at 120 s so a regression that idles-until-timer surfaces as a
    // failure rather than hanging the suite, while leaving enough headroom for
    // the larger internal timers under parallel load.
    let deadline = Instant::now() + Duration::from_secs(120);
    let outcome = loop {
        match rx.try_recv() {
            Ok(r) => break Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
        }
    };

    match outcome {
        Some(Ok(())) => {
            let _ = handle.join();
        }
        Some(Err(e)) => {
            let _ = handle.join();
            panic!(
                "persistent TLS acceptor did not survive a failed handshake: {e}\n\
                 The acceptor's next transport_accept never resumed after the \
                 failed-handshake trap completed -- the listener went deaf. OTP \
                 29.0.5 keeps the acceptor live (VERDICT listener_stayed_live)."
            );
        }
        None => {
            // Do not join: the scheduler thread is still driving and may never
            // stop, so joining would hang the test process. Leak it and fail.
            panic!(
                "persistent TLS acceptor run did not finish within the wall-clock \
                 cap. Either a trap completed without poking a scheduler-idle \
                 notify, so the parked acceptor was never re-driven, or the run \
                 outlived the entry process -- the acceptor never exits, so \
                 `run_entry` must return on the entry's own normal exit rather \
                 than waiting for the run queue to empty."
            );
        }
    }
}
