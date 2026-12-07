//! Purges and batch loads: `code_purge_probe` answers the same on the pinned OTP and on
//! both DREAM schedulers, and the worker pool never drops code a process still uses.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use dreamvm_core_actor::{CoreSubsystemHooks, DetachedSeqTraceToken, DetachedTerm};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeLoadError, CodeOpKind, CodeOpReceiptKey, CodeServer};
use dreamvm_core_exec::sim_cluster_multi::erlang_text;
use dreamvm_core_exec::{CodeOnLoadFailure, CompletedActorRecord, MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{ATOM_TRUE, AtomTable, RawWord};
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

const PROBE: &str = "code_purge_probe";
const WAIT: Duration = Duration::from_secs(5);

/// Scenarios that also run on OTP.
const SHARED: [&str; 5] = [
    "hard_purge",
    "soft_purge",
    "fun_calls_across_purges",
    "batches",
    "prepared_code_loads_once",
];

fn target(version: u32) -> String {
    format!(
        "-module(purge_target).\n-export([make_fun/0, hold/1, roam/1]).\n\
         make_fun() -> fun() -> {{ran, {version}}} end.\n\
         hold(Parent) -> Parent ! {{holding, self()}}, receive go -> ok end, ok.\n\
         %% Stays in this code while it moves from scheduler to scheduler.\n\
         roam(N) ->\n\
             _ = process_flag(scheduler, N rem 4 + 1),\n\
             erlang:yield(),\n\
             receive stop -> {version} after 0 -> roam(N + 1) end.\n"
    )
}

fn batch(module: &str, version: u32) -> String {
    format!("-module({module}).\n-export([version/0]).\nversion() -> {version}.\n")
}

struct Beams {
    probe: Vec<u8>,
    /// `erts_code_purger` and the preloaded modules it calls.
    preloaded: [Vec<u8>; 3],
    /// The probe's `Images`, flattened.
    images: [Vec<u8>; 7],
}

fn otp() -> OtpInstallation {
    let otp = OtpInstallation::discover().expect("discover pinned OTP");
    otp.require_canonical_beam().expect("canonical C BEAM");
    otp
}

/// Compiles each `(module, source)` in one run of `erl`.
fn compile<const N: usize>(sources: [(&str, String); N]) -> [Vec<u8>; N] {
    let dir = tempfile::tempdir().expect("create directory");
    let files: [PathBuf; N] =
        std::array::from_fn(|i| dir.path().join(i.to_string()).join(sources[i].0));
    for (file, (_, source)) in files.iter().zip(&sources) {
        std::fs::create_dir(file.parent().expect("parent")).expect("create directory");
        std::fs::write(file.with_extension("erl"), source).expect("write source");
    }
    let eval = "[{ok, _} = compile:file(F, [deterministic, report, {outdir, filename:dirname(F)}])
                 || F <- filelib:wildcard(\"*/*.erl\")],
                halt().";
    let output = output_bounded(
        Command::new(otp().executable("erl").expect("erl"))
            .current_dir(dir.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["-noshell", "-eval", eval]),
        WAIT,
    );
    assert!(output.status.success(), "{output:?}");
    files.map(|file| std::fs::read(file.with_extension("beam")).expect("read beam"))
}

fn beams() -> &'static Beams {
    static BEAMS: OnceLock<Beams> = OnceLock::new();
    BEAMS.get_or_init(|| {
        let on_load = "-module(batch_on_load).\n-on_load(init/0).\ninit() -> ok.\n";
        let [probe, images @ ..] = compile([
            (PROBE, include_str!("code_purge_probe.erl").to_owned()),
            ("purge_target", target(1)),
            ("purge_target", target(2)),
            ("batch_a", batch("batch_a", 1)),
            ("batch_b", batch("batch_b", 1)),
            ("batch_a", batch("batch_a", 2)),
            ("batch_b", batch("batch_b", 2)),
            ("batch_on_load", on_load.to_owned()),
        ]);
        Beams {
            probe,
            preloaded: ["erlang", "erts_internal", "erts_code_purger"].map(|module| {
                let ebin = otp().app_ebin("erts").expect("erts");
                std::fs::read(ebin.join(format!("{module}.beam"))).expect("read preloaded module")
            }),
            images,
        }
    })
}

/// The arguments of `code_purge_probe:run/8`.
fn run_args(atoms: &AtomTable, scenario: &str) -> Vec<DetachedTerm> {
    let scenario = DetachedTerm::immediate(RawWord::atom(atoms.intern(scenario)));
    let images = beams().images.iter().map(|bytes| {
        let mut heap = RegionOwner::with_capacity(16, 0);
        let (word, _) = heap
            .with_heap_mut(|heap| dreamvm_core_heap::binary::alloc_binary_raw(heap, bytes))
            .expect("binary");
        DetachedTerm::from_owner(&mut heap, word)
    });
    std::iter::once(scenario).chain(images).collect()
}

fn probe_code(atoms: &AtomTable) -> Arc<CodeServer> {
    let mut code = CodeServer::new();
    for bytes in beams().preloaded.iter().chain([&beams().probe]) {
        code.register_module(load_beam_module(bytes, atoms).expect("load"));
    }
    Arc::new(code)
}

fn returned_true(result: &Option<DetachedTerm>) -> bool {
    matches!(result, Some(DetachedTerm::Immediate(word)) if *word == RawWord::atom(ATOM_TRUE))
}

fn describe(record: Option<CompletedActorRecord>, atoms: &AtomTable) -> String {
    record.map_or_else(
        || "still running".to_owned(),
        |record| erlang_text(&record.exit_reason, atoms),
    )
}

fn run_on_sim(scenario: &str, with_purger: bool) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(2, 7, probe_code(&atoms), Arc::clone(&atoms));
    if with_purger {
        sim.spawn_beam_mfa("erts_code_purger", "start", &[]);
        sim.run_until_quiescent(2_000, 100);
    }
    let pid = sim.spawn_beam_mfa(PROBE, "run", &run_args(&atoms, scenario));
    sim.run_until_quiescent(2_000, 1_000_000);
    let record = sim.completed_record(pid);
    assert!(
        record
            .as_ref()
            .is_some_and(|r| returned_true(&r.normal_return)),
        "{scenario} on SimCluster: {}",
        describe(record, &atoms)
    );
}

fn run_on_pool(scenario: &str, with_purger: bool) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let pool = MultiSchedulerPool::new(4, probe_code(&atoms), Arc::clone(&atoms), 400);
    if with_purger {
        pool.spawn_beam_mfa("erts_code_purger", "start", &[]);
        let name = atoms.intern("erts_code_purger");
        wait_until(|| pool.dir.whereis_name(name).is_some());
    }
    let pid = pool.spawn_beam_mfa(PROBE, "run", &run_args(&atoms, scenario));
    let done = pool.wait_for_target_or_halt(pid, WAIT);
    let record = pool.completed_record(pid);
    assert!(
        done && record
            .as_ref()
            .is_some_and(|r| returned_true(&r.normal_return)),
        "{scenario} on MultiSchedulerPool: {}",
        describe(record, &atoms)
    );
}

fn wait_until(condition: impl Fn() -> bool) {
    for _ in 0..5_000 {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("condition not met within five seconds");
}

#[test]
fn purges_and_batch_loads_match_otp() {
    for scenario in SHARED {
        run_on_sim(scenario, true);
        run_on_pool(scenario, true);
    }

    let dir = tempfile::tempdir().expect("create directory");
    std::fs::write(dir.path().join(format!("{PROBE}.beam")), &beams().probe).expect("write");
    for (i, bytes) in beams().images.iter().enumerate() {
        std::fs::write(dir.path().join(format!("image{i}")), bytes).expect("write");
    }
    let eval = format!(
        "Args = [element(2, {{ok, _}} = file:read_file(\"image\" ++ integer_to_list(I)))
                 || I <- lists:seq(0, 6)],
         [begin
              true = apply({PROBE}, run, [Scenario | Args]),
              [begin code:purge(M), code:delete(M), code:purge(M) end
               || M <- [purge_target, batch_a, batch_b]]
          end || Scenario <- [{}]],
         halt().",
        SHARED.join(", ")
    );
    let output = output_bounded(
        Command::new(otp().executable("erl").expect("erl"))
            .current_dir(dir.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["+S", "4", "-noshell", "-pa", ".", "-eval", &eval]),
        WAIT,
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn fun_calls_into_old_code_wait_for_its_purge() {
    run_on_sim("fun_calls_wait_for_the_purge", false);
    run_on_pool("fun_calls_wait_for_the_purge", false);
}

/// A process that keeps moving between schedulers is never missed by the purge that
/// makes room for a third version.
#[test]
fn a_load_never_drops_code_a_migrating_process_runs() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let pool = MultiSchedulerPool::new(4, Arc::new(CodeServer::new()), Arc::clone(&atoms), 400);
    let load = |index: usize| {
        let module = load_beam_module(&beams().images[index], &atoms).expect("decode");
        pool.load_beam_module(module, WAIT)
    };
    load(0).expect("first version");
    let one = DetachedTerm::immediate(RawWord::small(1));
    let roamer = pool.spawn_beam_mfa("purge_target", "roam", &[one]);
    let origin = pool.dir.slot_for_pid(roamer).expect("live").route();
    wait_until(|| {
        pool.dir
            .slot_for_pid(roamer)
            .is_some_and(|slot| slot.route() != origin)
    });
    load(1).expect("second version");
    let third = load(0);
    assert!(
        matches!(
            third,
            Err(CodeOnLoadFailure::Load(CodeLoadError::NotPurged))
        ),
        "{:?}",
        third.err()
    );
    let stop = DetachedTerm::immediate(RawWord::atom(atoms.intern("stop")));
    assert!(pool.send_external(roamer, stop));
    assert!(pool.wait_for_target_or_halt(roamer, WAIT));
    let returned = pool.completed_record(roamer).expect("exited").normal_return;
    assert!(
        matches!(returned, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(1)),
        "{returned:?}"
    );
    load(0).expect("third version");
}

/// A load with an `on_load` function ends only once its owner's exit hooks have run.
#[test]
fn a_direct_load_waits_for_the_exit_hooks_of_its_owner() {
    struct HeldExits {
        entered: mpsc::Sender<()>,
        release: Arc<AtomicBool>,
    }
    impl CoreSubsystemHooks for HeldExits {
        fn on_actor_exit(
            &self,
            _: RawWord,
            _: u32,
            _: &DetachedTerm,
            _: Option<&DetachedSeqTraceToken>,
        ) {
            let _ = self.entered.send(());
            while !self.release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let pool = MultiSchedulerPool::new(2, Arc::new(CodeServer::new()), Arc::clone(&atoms), 400);
    let (entered_tx, entered) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    pool.dir.set_subsystems(Some(Arc::new(HeldExits {
        entered: entered_tx,
        release: Arc::clone(&release),
    })));
    let load = |timeout| {
        let module = load_beam_module(&beams().images[6], &atoms).expect("decode");
        pool.load_beam_module(module, timeout).map(drop)
    };
    let name = atoms.intern("batch_on_load");
    let is_loaded = || pool.latest_code_server().get_active(name).is_some();

    std::thread::scope(|scope| {
        let loading = scope.spawn(|| load(WAIT));
        let ran = entered.recv_timeout(WAIT);
        std::thread::sleep(Duration::from_millis(50));
        let early = loading.is_finished() || is_loaded();
        release.store(true, Ordering::Release);
        ran.expect("the `on_load` function returned");
        assert!(!early, "the load ended before the exit hook");
        loading.join().expect("no panic").expect("loaded");
    });
    assert!(is_loaded());
}

/// A fetch that an autoloader change overtakes is repeated, and the new autoloader's
/// module is the one that loads.
#[test]
fn an_autoloader_change_during_a_fetch_repeats_it() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let code = Arc::new(CodeServer::new());
    let weak = Arc::downgrade(&code);
    let serve = |image: usize| Some((beams().images[image].clone(), "batch_a.beam".to_owned()));
    code.set_autoloader(Arc::new(move |_: &str, _: &[String]| {
        let code = weak.upgrade().expect("the pool holds it");
        code.set_autoloader(Arc::new(move |_: &str, _: &[String]| serve(4)));
        serve(2)
    }));
    let pool = MultiSchedulerPool::new(2, code, Arc::clone(&atoms), 400);
    let pid = pool.spawn_beam_mfa("batch_a", "version", &[]);
    assert!(pool.wait_for_target_or_halt(pid, WAIT));
    let returned = pool.completed_record(pid).expect("exited").normal_return;
    assert!(
        matches!(returned, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(2)),
        "{returned:?}"
    );
}

/// Reading a module from the code path holds up no other code change.
#[test]
fn a_slow_autoload_leaves_the_coordinator_free() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let code = CodeServer::new();
    let (entered_tx, entered) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&release);
    code.set_autoloader(Arc::new(move |name: &str, _: &[String]| {
        if name != "batch_a" {
            return None;
        }
        let _ = entered_tx.send(());
        while !gate.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Some((beams().images[2].clone(), "batch_a.beam".to_owned()))
    }));
    let pool = MultiSchedulerPool::new(2, Arc::new(code), Arc::clone(&atoms), 400);
    let first = pool.spawn_beam_mfa("batch_a", "version", &[]);
    entered.recv_timeout(WAIT).expect("autoload starts");

    let (loaded_tx, loaded) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let module = load_beam_module(&beams().images[3], &atoms).expect("decode");
            let _ = loaded_tx.send(pool.load_beam_module(module, WAIT).is_ok());
        });
        let other = loaded.recv_timeout(WAIT);
        release.store(true, Ordering::Release);
        assert_eq!(other, Ok(true), "another module loads meanwhile");
    });
    assert!(pool.wait_for_target_or_halt(first, WAIT));
    let returned = pool.completed_record(first).expect("exited").normal_return;
    assert!(
        matches!(returned, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(1)),
        "{returned:?}"
    );
    assert!(entered.try_recv().is_err(), "the module is fetched once");
}

/// A process killed while it waits for a code operation leaves no receipt.
#[test]
fn a_dead_caller_leaves_no_receipt() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(1, 7, probe_code(&atoms), Arc::clone(&atoms));
    let module = DetachedTerm::immediate(RawWord::atom(atoms.intern(PROBE)));
    let pid = sim.spawn_beam_mfa("erlang", "delete_module", &[module]);
    assert!(sim.shards[0].step_one_turn(1_000));
    let next = sim.code_server.alloc_code_op_id();
    let receipt = CodeOpReceiptKey {
        caller: pid.0,
        op_id: next - 1,
        kind: CodeOpKind::Delete,
    };
    sim.abort_call_actor(pid);
    assert!(sim.service_code_traps(), "the operation was staged");
    assert_eq!(sim.code_server.peek_code_op_outcome(receipt), None);
}
