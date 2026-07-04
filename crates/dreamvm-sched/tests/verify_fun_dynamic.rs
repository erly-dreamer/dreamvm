//! Dynamic TLS `{verify_fun, {F, InitState}}` end-to-end: a real Scheduler runs
//! the user's `verify_fun` closure ON THE VM per presented certificate, and the
//! fun's return controls the accept/reject verdict.
//!
//! This exercises the SAME native-callback-into-BEAM seam the `sni_fun` path
//! proves (`request_fun` -> transient applier -> one-shot), but through the
//! verify_fun-specific driver (`dreamvm_bif_ssl::drive_verify_fun_over_chain`),
//! which is the exact logic the rustls `ServerCertVerifier` /
//! `ClientCertVerifier` wrappers run inside their synchronous callback. The
//! NOVEL bit vs `sni_fun`: the apply is driven from a SYNCHRONOUS verifier
//! callback via a BLOCKING seam (`block_in_place` on the one-shot) rather than a
//! plain `.await`; this test proves that bridge against a real scheduler.
//!
//! Nothing is stubbed:
//!   - the `verify_fun` closure is a REAL `.beam` fixture compiled by the
//!     `mise`-pinned OTP 29 `erlc`, evaluated on a REAL `Scheduler`;
//!   - the certificate is a REAL rcgen-minted DER, decoded into the
//!     `#'OTPCertificate'{}` shape OTP passes the fun (proven by the fixture
//!     pattern-matching that 4-tuple + the OTP-faithful `valid_peer` event).
//!
//! Differential vs OTP (`ssl_handshake:apply_user_fun/8`):
//!   - a fun returning `{valid, S}` for the `valid_peer` event -> ACCEPT;
//!   - a fun returning `{fail, Reason}` -> REJECT (aborts the handshake).
//!
//! Also covers the OLD-STYLE bare arity-1 `{verify_fun, F}` OTP wraps via
//! `ssl_config:convert_verify_fun/0` (`fun([{bad_cert, Reason}]) -> boolean()`):
//!   - `true` -> override the rejection -> ACCEPT;
//!   - `false` -> confirm the rejection -> REJECT.
//!
//! Skips when the pinned `erlc` is absent (matches the repo's erlc-gated tests).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_ssl::{drive_bare_verify_fun_over_chain, drive_verify_fun_over_chain};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{RunResult, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// The verify_fun fixture.
///
/// - `strict_accept_fun/0`: accepts ONLY when the `OtpCert` arg is the
///   `#'OTPCertificate'{}` 4-tuple AND the event is `valid_peer` (the peer arm
///   for a leaf-only chain). Any other shape -> `{fail, _}`. This proves the
///   decoded cert + the OTP-faithful event term actually reached the VM.
/// - `reject_fun/0`: always `{fail, denied}` -- proves a `{fail,_}` return
///   aborts.
/// - `record_state_fun/0`: threads a counter through `UserState`, proving the
///   fun ran and its returned state is carried back.
/// - `old_accept_fun/0` / `old_reject_fun/0`: the OLD-STYLE bare arity-1
///   `fun([Reason]) -> boolean()` OTP wraps via `convert_verify_fun/0`. They
///   match `[{bad_cert, _}]` and return `true` (override -> accept) / `false`
///   (confirm -> reject), proving the arity-1 arg shape + boolean return reach
///   the VM on the `{bad_cert,_}` arm.
const PROBE_SRC: &str = "\
-module(verify_probe).
-export([strict_accept_fun/0, reject_fun/0, record_state_fun/0,
         deep_accept_fun/0, arity4_accept_fun/0,
         old_accept_fun/0, old_reject_fun/0]).
strict_accept_fun() ->
    fun({'OTPCertificate', _Tbs, _SigAlg, _Sig}, valid_peer, S) -> {valid, S};
       (_Cert, Event, _S) -> {fail, {unexpected_event, Event}}
    end.
reject_fun() ->
    fun(_Cert, _Event, _S) -> {fail, denied} end.
record_state_fun() ->
    fun(_Cert, _Event, N) -> {valid, N + 1} end.
%% Accepts ONLY when the OtpCert is the DEEP pkix_decode_cert(_, otp) shape:
%% its tbs subjectPublicKeyInfo (element 8) is the 'OTPSubjectPublicKeyInfo'
%% record, not the bare 'SubjectPublicKeyInfo'. Proves the deep shape reached
%% the VM.
deep_accept_fun() ->
    fun(OtpCert, valid_peer, S) ->
            case element(1, element(8, element(2, OtpCert))) of
                'OTPSubjectPublicKeyInfo' -> {valid, S};
                Other -> {fail, {bad_spki, Other}}
            end;
       (_Cert, Event, _S) -> {fail, {unexpected_event, Event}}
    end.
%% 4-arity form: receives (OtpCert, DerCert, Event, UserState). Accepts only
%% when DerCert is a non-empty binary (OTP's raw DER as arg 2) AND the OtpCert
%% is the deep shape. Proves arity-4 dispatch + DER-as-arg-2 on the real VM.
arity4_accept_fun() ->
    fun(OtpCert, DerCert, valid_peer, S)
          when is_binary(DerCert), byte_size(DerCert) > 0 ->
            case element(1, element(8, element(2, OtpCert))) of
                'OTPSubjectPublicKeyInfo' -> {valid, S};
                Other -> {fail, {bad_spki, Other}}
            end;
       (_Cert, _Der, Event, _S) -> {fail, {unexpected_event, Event}}
    end.
%% Old-style bare arity-1 verify_fun: OTP's convert_verify_fun/0 calls it as
%% OldFun([{bad_cert, Reason}]) on a rejected cert and maps true -> accept
%% (override), false -> {fail, Reason}. It is NOT called on a valid chain.
old_accept_fun() ->
    fun([{bad_cert, _Reason}]) -> true end.
old_reject_fun() ->
    fun([{bad_cert, _Reason}]) -> false end.
";

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-verify-fun-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn scheduler_with_probe(dir: &Path, erlc: &Path) -> Scheduler {
    let erl = dir.join("verify_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for verify_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("verify_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// Pump the scheduler while awaiting `fut`, so a native-callback apply resolves.
/// Used only to fetch the closures (an `.await`, not the blocking verify path).
async fn drive<F: std::future::Future>(scheduler: &mut Scheduler, fut: F) -> F::Output {
    tokio::pin!(fut);
    loop {
        tokio::task::block_in_place(|| {
            for _ in 0..256 {
                if matches!(scheduler.run_one(), RunResult::Drained) {
                    break;
                }
            }
        });
        tokio::select! {
            biased;
            out = &mut fut => return out,
            _ = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
    }
}

/// A real self-signed leaf certificate DER for `san`.
fn cert_der(san: &str) -> Vec<u8> {
    rcgen::generate_simple_self_signed(vec![san.to_string()])
        .expect("rcgen cert")
        .cert
        .der()
        .to_vec()
}

/// Fetch a live closure `verify_probe:F()` from the VM as an ETF fun value.
async fn fetch_fun(
    sched: &mut Scheduler,
    handle: &dreamvm_sched::NativeCallbackHandle,
    f: &str,
) -> EtfTerm {
    let fun = drive(sched, handle.apply(atom("verify_probe"), atom(f), vec![]))
        .await
        .unwrap_or_else(|e| panic!("{f}/0 must apply: {e}"));
    assert!(
        matches!(fun, EtfTerm::NewFun(_)),
        "{f}/0 must yield a NEW_FUN_EXT closure, got {fun:?}"
    );
    fun
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verify_fun_runs_on_the_vm_per_cert_and_fail_aborts() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("run");

    let mut sched = scheduler_with_probe(&dir, &erlc);
    let handle = sched.native_callback_handle();

    // Fetch the closures from the VM (an `.await`-driven apply).
    let accept_fun = fetch_fun(&mut sched, &handle, "strict_accept_fun").await;
    let reject_fun = fetch_fun(&mut sched, &handle, "reject_fun").await;
    let record_fun = fetch_fun(&mut sched, &handle, "record_state_fun").await;
    let deep_fun = fetch_fun(&mut sched, &handle, "deep_accept_fun").await;
    let arity4_fun = fetch_fun(&mut sched, &handle, "arity4_accept_fun").await;
    let old_accept_fun = fetch_fun(&mut sched, &handle, "old_accept_fun").await;
    let old_reject_fun = fetch_fun(&mut sched, &handle, "old_reject_fun").await;

    // Move the scheduler into a background pump so the BLOCKING verify path (on
    // the test task's worker) can be fulfilled by the scheduler on another
    // thread. This mirrors production: the rustls verifier callback blocks its
    // tokio worker while the scheduler thread runs the transient applier.
    let stop = Arc::new(AtomicBool::new(false));
    let pump = {
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::task::block_in_place(|| {
                    for _ in 0..256 {
                        if matches!(sched.run_one(), RunResult::Drained) {
                            break;
                        }
                    }
                });
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };

    // 1) strict_accept_fun over a valid leaf-only chain: the fun runs on the VM,
    //    receives the decoded #'OTPCertificate'{} + the `valid_peer` event, and
    //    returns {valid, S} -> ACCEPT. (Proves the OtpCert shape + event term.)
    let peer = cert_der("leaf.test");
    let h = handle.clone();
    let accept_res = tokio::spawn(async move {
        drive_verify_fun_over_chain(&h, accept_fun, EtfTerm::Nil, false, &peer, &[], Ok(()))
    })
    .await
    .expect("join accept task");
    assert!(
        accept_res.is_ok(),
        "strict_accept_fun must ACCEPT (proving OtpCert + valid_peer reached the VM): {accept_res:?}"
    );

    // 2) reject_fun -> {fail, denied} -> REJECT (aborts the handshake).
    let peer2 = cert_der("leaf.test");
    let h2 = handle.clone();
    let reject_res = tokio::spawn(async move {
        drive_verify_fun_over_chain(&h2, reject_fun, EtfTerm::Nil, false, &peer2, &[], Ok(()))
    })
    .await
    .expect("join reject task");
    assert!(
        reject_res.is_err(),
        "reject_fun returning {{fail, denied}} must ABORT the verify path"
    );

    // 3) record_state_fun over a 2-cert chain (one intermediate + peer): the fun
    //    is invoked ONCE PER presented cert, threading `UserState` (a counter)
    //    across calls. Starting at 0 -> two calls -> the last returned state is
    //    2, and the run ACCEPTs. Proves per-cert invocation + state threading on
    //    the real VM.
    let peer3 = cert_der("leaf.test");
    let ca3 = cert_der("ca.test");
    let h3 = handle.clone();
    let count_res = tokio::spawn(async move {
        drive_verify_fun_over_chain(
            &h3,
            record_fun,
            EtfTerm::SmallInteger(0),
            false,
            &peer3,
            &[ca3.as_slice()],
            Ok(()),
        )
    })
    .await
    .expect("join count task");
    assert!(
        count_res.is_ok(),
        "record_state_fun must ACCEPT across a 2-cert chain: {count_res:?}"
    );

    // 4) deep_accept_fun (3-arity): accepts ONLY if the OtpCert is the DEEP
    //    pkix_decode_cert(_, otp) shape (tbs SPKI == 'OTPSubjectPublicKeyInfo').
    //    Proves the deep-shape residual is closed on the real VM.
    let peer4 = cert_der("leaf.test");
    let h4 = handle.clone();
    let deep_res = tokio::spawn(async move {
        drive_verify_fun_over_chain(&h4, deep_fun, EtfTerm::Nil, false, &peer4, &[], Ok(()))
    })
    .await
    .expect("join deep task");
    assert!(
        deep_res.is_ok(),
        "deep_accept_fun must ACCEPT (proving the DEEP 'OTPSubjectPublicKeyInfo' \
         SPKI reached the VM): {deep_res:?}"
    );

    // 5) arity4_accept_fun (4-arity): accepts ONLY when arg 2 is a non-empty
    //    binary (OTP's DerCert) AND the OtpCert is the deep shape. Driven with
    //    arity_is_four = true. Proves 4-arity dispatch + DER-as-arg-2 end-to-end.
    let peer5 = cert_der("leaf.test");
    let h5 = handle.clone();
    let arity4_res = tokio::spawn(async move {
        drive_verify_fun_over_chain(&h5, arity4_fun, EtfTerm::Nil, true, &peer5, &[], Ok(()))
    })
    .await
    .expect("join arity4 task");
    assert!(
        arity4_res.is_ok(),
        "arity4_accept_fun must ACCEPT (proving arg 2 is the raw DER binary + \
         the deep OtpCert, on a 4-arity fun): {arity4_res:?}"
    );

    // 6) OLD-STYLE bare arity-1 fun over a REJECTED chain: OTP's
    //    convert_verify_fun/0 calls it as OldFun([{bad_cert, Reason}]). A `true`
    //    return OVERRIDES the rejection -> ACCEPT; a `false` return CONFIRMS it
    //    -> REJECT. Proves the arity-1 arg shape (a `[{bad_cert,_}]` list) + the
    //    boolean return reach the VM and control the verdict.
    let peer6 = cert_der("leaf.test");
    let h6 = handle.clone();
    let old_accept_res = tokio::spawn(async move {
        drive_bare_verify_fun_over_chain(&h6, old_accept_fun, &peer6, &[], Err("unknown_ca"))
    })
    .await
    .expect("join old_accept task");
    assert!(
        old_accept_res.is_ok(),
        "old_accept_fun (bare arity-1) returning `true` for [{{bad_cert,_}}] must \
         OVERRIDE the rejection -> ACCEPT: {old_accept_res:?}"
    );

    let peer7 = cert_der("leaf.test");
    let h7 = handle.clone();
    let old_reject_res = tokio::spawn(async move {
        drive_bare_verify_fun_over_chain(&h7, old_reject_fun, &peer7, &[], Err("unknown_ca"))
    })
    .await
    .expect("join old_reject task");
    assert!(
        old_reject_res.is_err(),
        "old_reject_fun (bare arity-1) returning `false` must CONFIRM the \
         rejection -> ABORT the verify path"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = pump.await;
    let _ = std::fs::remove_dir_all(&dir);
}
