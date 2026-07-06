//! Persistent TLS acceptor liveness after a failed handshake.
//!
//! Pins the bug filed in `docs/process/backlog.md` ("Persistent TLS acceptor
//! wedges after a client aborts the handshake"): a server that loops
//! `ssl:transport_accept/2` -> `ssl:handshake/2` must keep accepting NEW
//! connections after one client FAILS the handshake.
//!
//! ## The wedge seam
//!
//! A blocking-I/O BIF (`ssl:transport_accept`, `ssl:connect`) traps via
//! `dreamvm_bif_inet::trap_io`, which spawns the I/O work as a tokio task and
//! parks the calling process `TrapWaiting`. The scheduler resumes the process
//! when `resume_completed_traps` polls the (already-ready) `JoinHandle`. But the
//! trap-completion did NOT poke any scheduler-idle notify: when the run queue
//! drains with the acceptor parked `TrapWaiting` AND a `receive ... after T`
//! timer pending, the scheduler parks in `park_until_next_timer` /
//! `do_park_until_next_timer`, whose `tokio::select!` (and `thread::sleep`
//! fallback) waits on port-data and socket-delivery notifies but NOT on trap
//! completion -- so a trap that resolves mid-park is not noticed until the timer
//! deadline fires (multi-second `transport_accept` / `recv` timeouts), which
//! presents as a deaf listener.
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
//! This drives the real [`Scheduler::run_entry`] loop (NOT `BootExecutor`),
//! because `run_entry` parks via `park_until_next_timer` -- the exact idle path
//! that lacks the trap-completion wake. `BootExecutor`'s `has_trap_waiting`
//! 1 ms re-poll masks the bug.
//!
//! ## OTP differential (ADR 0008)
//!
//! Verified against OTP 29.0.1: the equivalent `ssl:transport_accept` +
//! `ssl:handshake` loop survives the failed handshake and reports two accept
//! outcomes (VERDICT `listener_stayed_live`). DREAM must match.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{EntryPoint, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

fn lower_module(sched: &Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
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
        sched.register_module(Arc::new(module.clone()));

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
        let cert_arg = Term::binary(cert_pem.to_string_lossy().as_bytes().to_vec());
        let key_arg = Term::binary(key_pem.to_string_lossy().as_bytes().to_vec());

        let entry = sched.spawn(
            module,
            EntryPoint {
                function: run_fn,
                args: vec![cert_arg, key_arg],
            },
            SpawnOpts::default(),
        );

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
                 29.0.1 keeps the acceptor live (VERDICT listener_stayed_live)."
            );
        }
        None => {
            // Do not join: the scheduler thread is wedged idling on the trap with
            // no completion wake; joining would hang the test process. Leak it
            // and fail.
            panic!(
                "persistent TLS acceptor wedged after a failed handshake \
                 (no result within the wall-clock cap). The failed-handshake \
                 trap completed without poking any scheduler-idle notify, so the \
                 parked acceptor was not re-driven."
            );
        }
    }
}

/// Walk a proper list term to a Vec (kept for potential richer assertions).
#[allow(dead_code)]
fn list_to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                out.push(h.clone());
                cur = tl.clone();
            }
            _ => break,
        }
    }
    out
}
