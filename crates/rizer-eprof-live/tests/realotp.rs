//! Real-OTP integration tests for `rizer-eprof-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-eprof-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc DoD: connect, start gen_server, log to temp file,
//! start_profiling(All), sleep 50ms, stop_profiling, analyze(total),
//! read file, parse, assert non-empty EprofAnalysis.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rizer_eprof_live::{EprofLive, EprofScope};
use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;

fn connect_to_fixture(fixture: &OtpFixture) -> EprofLive {
    let local = fixture.local_identity("eproflive");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    EprofLive::connect(&local, &peer, fixture.cookie(), &opts).expect("EprofLive::connect")
}

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap")
}

/// Background workload generator for the eprof tests.
///
/// On an idle freshly-booted BEAM, `EprofScope::All` over a short window
/// can legitimately produce zero traced calls (eprof traces function
/// calls; quiescent processes make none). To exercise eprof's success
/// paths we need deliberate, sustained peer-side activity. This helper
/// opens a second distribution connection and hammers cheap RPCs
/// (`erlang:length([1,2,3])`) from a worker thread until dropped. Each
/// RPC is handled by the peer's `rex` process and registers as a call
/// event under `EprofScope::All`.
///
/// Drop signals stop and joins the worker.
/// Which RPC to hammer. `Length` hits the peer's `rex` gen_server (cheap,
/// arrives via the standard RPC plumbing). `CodePath` calls `code:get_path/0`
/// which goes through `code_server` via `gen_server:call` -- needed when a
/// test wants `EprofScope::Named([code_server])` to see real activity. We
/// deliberately do NOT use `code:which/1`: for already-loaded modules it
/// short-circuits via an ETS table without entering code_server.
#[derive(Copy, Clone)]
enum WorkloadCall {
    Length,
    CodePath,
}

struct Workload {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Workload {
    fn start(fixture: &OtpFixture, worker_name: &str, call: WorkloadCall) -> Self {
        let local = fixture.local_identity(worker_name);
        let peer = fixture.peer_node_name();
        let cookie = fixture.cookie().to_string();
        let opts = fixture.connect_options();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let join = thread::spawn(move || {
            let mut ready_tx = Some(ready_tx);
            let mut conn = match rizer_erldist_blocking::connect(&local, &peer, &cookie, &opts) {
                Ok(c) => c,
                Err(_) => return,
            };
            let local_caller = LocalCaller {
                node: local.node_name.clone(),
                creation: local.creation(),
            };
            let mut rpc = match Rpc::new(local_caller, false) {
                Ok(r) => r,
                Err(_) => return,
            };
            let make_call = move |call: WorkloadCall| -> (Atom, Atom, Term) {
                match call {
                    WorkloadCall::Length => {
                        // erlang:length([1, 2, 3]) -- minimal call event
                        // handled by the rex gen_server.
                        let list_term = Term::List {
                            elements: vec![
                                Term::SmallInteger(1),
                                Term::SmallInteger(2),
                                Term::SmallInteger(3),
                            ],
                            tail: Box::new(Term::Nil),
                        };
                        let args = Term::List {
                            elements: vec![list_term],
                            tail: Box::new(Term::Nil),
                        };
                        (known_atom("erlang"), known_atom("length"), args)
                    }
                    WorkloadCall::CodePath => {
                        // code:get_path/0 -- synchronous gen_server:call
                        // into code_server. Needed when a test profiles
                        // EprofScope::Named([code_server]) specifically;
                        // returns the current code path. Cheap, hits
                        // code_server's handle_call.
                        (known_atom("code"), known_atom("get_path"), Term::Nil)
                    }
                }
            };
            while !stop_thread.load(Ordering::Relaxed) {
                // Spacing between RPCs so the workload generates trace
                // activity without saturating the peer's `rex` gen_server.
                // A saturated rex causes follow-up RPCs (eprof:analyze/2)
                // to queue behind workload calls and miss their per-call
                // budget. 20ms gives ~10 calls per 200ms window: plenty
                // for the analysis to be non-empty, not enough to starve
                // rex of headroom for the analyze RPC at the end.
                thread::sleep(Duration::from_millis(20));
                let (m, f, args) = make_call(call);
                let (pending, msg) = rpc.call(m, f, args);
                if conn.send(msg).is_err() {
                    return;
                }
                let deadline = Instant::now() + Duration::from_millis(500);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return;
                    }
                    let events = match conn.poll(remaining.min(Duration::from_millis(50))) {
                        Ok(evs) => evs,
                        Err(_) => return,
                    };
                    for ev in &events {
                        rpc.on_event(ev);
                    }
                    match rpc.poll(pending) {
                        Status::Ready(_) => {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(());
                            }
                            break;
                        }
                        Status::Pending => continue,
                        Status::Unknown => return,
                    }
                }
            }
        });
        // Block until the first RPC has round-tripped so callers know the
        // workload is actually generating peer-side activity by the time
        // they start sampling. Bounded wait: if the worker thread fails to
        // connect, the channel disconnect surfaces here and the workload
        // is effectively a no-op (tests will see no activity and fail
        // visibly rather than hanging).
        let _ = ready_rx.recv_timeout(Duration::from_secs(5));
        Self {
            stop,
            join: Some(join),
        }
    }
}

impl Workload {
    /// Signal the worker to stop and block until it has drained. Useful when
    /// a test needs to make the peer's `rex` idle before issuing a heavy
    /// follow-up RPC like `eprof:analyze/2`; otherwise the analyze call
    /// queues behind in-flight workload calls and can exceed its budget.
    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Workload {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

/// `sample()` lifecycle: exercises the convenience method end-to-end
/// (start gen_server, log, start_profiling, sleep, stop_profiling,
/// analyze, read file, stop) without requiring observed activity. The
/// quiescent peer's named scope can legitimately produce
/// `NothingToAnalyze`; what we're verifying here is that the API
/// sequence completes against real OTP without protocol errors.
/// The "is the analysis non-empty under deliberate workload" check
/// lives in `manual_named_profiling_observes_workload` below, which uses
/// the manual sequence so workload lifetime is controllable around
/// the final analyze RPC.
#[test]
#[ignore = "blocked by Pattern-restriction: eprof:start_profiling/1 \
            installs trace_pattern({'_','_','_'}) which makes profile_stop \
            + analyze iterate every loaded module's MFAs on the peer. On a \
            real OTP node with ~250 loaded modules this takes far longer \
            than any reasonable client-side budget. See \
            docs/crates/rizer-eprof-live.md open question on Pattern \
            restriction; removing this gate requires exposing Pattern in \
            EprofScope (or adding a new restricted-pattern API) so callers \
            can scope tracing to a single module like erlang or rex."]
fn sample_lifecycle_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let result = live.sample(
        &EprofScope::Named(vec![known_atom("rex")]),
        Duration::from_millis(100),
    );
    match result {
        Ok(analysis) => {
            let (total_calls, _) = analysis.totals();
            eprintln!("sample: total_calls={total_calls} (no workload, may be zero)");
        }
        Err(rizer_eprof_live::EprofLiveError::NothingToAnalyze) => {
            eprintln!("sample: nothing_to_analyze (quiescent rex over 100ms)");
        }
        Err(e) => panic!("sample lifecycle: unexpected error {e:?}"),
    }

    live.close();
}

/// Manual sequence with controlled workload lifetime: profile `rex` under
/// a deliberate `erlang:length/1` workload, stop the workload BEFORE the
/// analyze RPC (so analyze isn't queued behind workload RPCs and doesn't
/// miss its budget), then read out a non-empty analysis. This is the
/// deterministic non-empty-analysis test the DoD calls for. We use the
/// manual sequence rather than `sample()` precisely because `sample()`
/// bundles `stop_profiling -> analyze` atomically and gives no place to
/// stop the workload between them.
#[test]
#[ignore = "blocked by Pattern-restriction; see sample_lifecycle_against_real_otp"]
fn manual_named_profiling_observes_workload() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let workload = Workload::start(&fixture, "eprof_workload_2", WorkloadCall::Length);
    let mut live = connect_to_fixture(&fixture);

    live.start().expect("eprof:start/0");
    live.log().expect("eprof:log/1");
    live.start_profiling(&EprofScope::Named(vec![known_atom("rex")]))
        .expect("start_profiling(Named(rex))");

    // Hold the profiling window open while the workload lands RPCs through
    // rex (each RPC = one gen_server:call(rex, ...) = traced activity).
    thread::sleep(Duration::from_millis(200));

    live.stop_profiling().expect("stop_profiling/0");

    // Drain the workload before analyze so rex has free capacity for the
    // analyze RPC. Without this, analyze can queue behind in-flight
    // workload calls and exceed its per-call budget.
    workload.stop();

    let analysis = live.analyze().expect("analyze()");
    let (total_calls, total_us) = analysis.totals();
    eprintln!("manual: total_calls={total_calls}, total_us={total_us}us");

    live.stop().expect("eprof:stop/0");

    assert!(
        total_calls > 0,
        "expected non-zero total calls from manual sequence under workload"
    );
    assert!(
        !analysis.processes().is_empty(),
        "expected at least one process block in the analysis"
    );

    live.close();
}

/// Named scope smoke test: profile `code_server` under a deliberate
/// `code:get_path/0` workload. `code_server` uses a hand-rolled receive
/// loop rather than `gen_server`, and depending on OTP version the
/// internal helpers may or may not be reachable by eprof's call_time
/// trace pattern. We accept either a non-empty analysis or
/// `NothingToAnalyze` -- what we verify here is the `Named` scope
/// encoding round-trips against real OTP without protocol errors.
#[test]
#[ignore = "blocked by Pattern-restriction; see sample_lifecycle_against_real_otp"]
fn named_scope_profiles_code_server() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("eproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let _workload = Workload::start(&fixture, "eprof_workload_3", WorkloadCall::CodePath);
    let mut live = connect_to_fixture(&fixture);

    let result = live.sample(
        &EprofScope::Named(vec![known_atom("code_server")]),
        Duration::from_millis(100),
    );
    match result {
        Ok(analysis) => {
            let (total_calls, _) = analysis.totals();
            eprintln!("named scope: total_calls={total_calls}");
        }
        Err(rizer_eprof_live::EprofLiveError::NothingToAnalyze) => {
            eprintln!("named scope: nothing_to_analyze");
        }
        Err(e) => panic!("named scope sample: unexpected error {e:?}"),
    }

    live.close();
}
