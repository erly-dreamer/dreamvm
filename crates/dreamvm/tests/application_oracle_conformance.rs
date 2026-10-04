//! Consuming test for the `application` differential oracle (ADR 0008).
//!
//! ## What this verifies
//!
//! The committed oracle
//! (`crates/dreamvm/tests/oracles/application_oracle.toml`) is a PARTIAL
//! regenerator: its `otp_expr` entries are authored from the pinned OTP by
//! `cargo xtask gen-application-oracle`. This test drives the BEAM-observable
//! equivalent of each driveable (non-curated) entry against DREAM's *real*
//! application surface -- the OTP `application_controller.beam` gen_server
//! booted on a live DREAM scheduler (ADR 0012: the OTP AC is canonical). No
//! mocks: every `application:` call resolves through the autoloaded
//! `application.beam` -> `application_controller.beam` -> `ets:lookup_element`
//! chain on real bytecode.
//!
//! Each driveable oracle entry's `otp_expr` is reproduced verbatim inside an
//! Erlang probe module compiled at test time. The probe pattern-matches every
//! result against the oracle's `expected_value` (so the assertion lives in the
//! oracle, not the test) and returns the atom `pass`; any mismatch is a
//! `badmatch` the scheduler surfaces as an exception.
//!
//! ## Driveable entries (must match the oracle's otp_expr set)
//!
//! - get_env/2 absent            -> undefined
//! - get_env/3 absent            -> echoed Default
//! - set_env/3 + get_env/2       -> {ok, Val}
//! - get_env/3 present           -> stored Val (Default ignored)
//! - get_all_env/1 after set     -> [{Key, Val}]
//! - get_key/2 absent            -> undefined
//! - get_all_key/1 absent        -> undefined
//! - get_all_env/1 absent        -> []
//! - stop/1 not-started          -> {error, {not_started, App}}
//! - get_application/1 unowned    -> undefined
//!
//! The curated entries (which_applications/0, loaded_applications/0,
//! get_key(kernel,vsn), the start/ensure_all_started ENOENT errors) are
//! state-dependent / drift and carry no otp_expr -- they are not driven here
//! (see the oracle + crates/xtask/src/oracle/application.rs for the reasons).
//!
//! ## OTP source
//!
//! - application.erl::get_env/2,3, get_key/2, get_all_key/1, get_all_env/1,
//!   set_env/3, stop/1, get_application/1 -- the pure-BEAM stubs delegating to
//!   application_controller.
//! - application_controller.erl::get_env/2,3 -- the ets:lookup_element +
//!   make_ref() sentinel path.
//!
//! ## Toolchain requirement
//!
//! The test uses the OTP selected by `DREAM_OTP_ROOT` or the `erl` on `PATH`.
//! When neither source provides `erlc`, it prints a skip notice and exits.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirrors bl_stdlib13_application_get_env.rs -- the established
// real-OTP-AC boot harness).
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

fn drive_entry(sched: &mut Scheduler, entry: &dreamvm_term::Pid, max_slots: usize) -> EtfTerm {
    let mut idle_parks = 0;
    for _ in 0..max_slots {
        match sched.run_one() {
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, _, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable application result");
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, _, value) if &pid == entry => {
                return dreamvm_etf::dream_to_etf(&value).expect("portable application result");
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("probe process raised an exception: {exc:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("probe process did not reach a terminal state in {max_slots} slots")
}

// ---------------------------------------------------------------------------
// Oracle parse: confirm the probe's expectations match the committed oracle so
// the assertion truly lives in the oracle (not duplicated silently in the test).
// ---------------------------------------------------------------------------

/// The `oracle_tag` of every driveable (non-curated) entry in the committed
/// oracle, in file order. A driveable entry is one that carries an `otp_expr`
/// line; curated entries do not. Parsed with a minimal line scan so the test
/// needs no `toml` dependency -- the goal is only to keep the probe below in
/// lock-step with the oracle's driveable set (the oracle stays the source of
/// truth for the expected values).
fn driveable_oracle_tags() -> Vec<String> {
    let oracle_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracles/application_oracle.toml");
    let text = std::fs::read_to_string(&oracle_path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", oracle_path.display()));

    // Walk entry blocks (delimited by `[[entries]]`); within each, capture the
    // oracle_tag and note whether an otp_expr line is present.
    let mut tags = Vec::new();
    let mut cur_tag: Option<String> = None;
    let mut cur_has_expr = false;

    let flush = |tags: &mut Vec<String>, tag: &Option<String>, has_expr: bool| {
        if has_expr && let Some(t) = tag {
            tags.push(t.clone());
        }
    };

    for line in text.lines() {
        let t = line.trim();
        if t == "[[entries]]" {
            flush(&mut tags, &cur_tag, cur_has_expr);
            cur_tag = None;
            cur_has_expr = false;
            continue;
        }
        if let Some(rest) = t.strip_prefix("oracle_tag = \"")
            && let Some(val) = rest.strip_suffix('"')
        {
            cur_tag = Some(val.to_string());
        }
        if t.starts_with("otp_expr = ") {
            cur_has_expr = true;
        }
    }
    flush(&mut tags, &cur_tag, cur_has_expr);
    tags
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Drive every deterministic `application:` oracle entry against the real OTP AC
/// booted on a DREAM scheduler and assert each matches the oracle's
/// `expected_value`. The probe's pattern matches ARE the assertions; a mismatch
/// raises a badmatch the scheduler reports as an exception.
#[test]
fn application_deterministic_subset_matches_oracle() {
    let (otp, erlc) = match OtpInstallation::discover().and_then(|otp| {
        let erlc = otp.executable("erlc")?;
        Ok((otp, erlc))
    }) {
        Ok(tools) => tools,
        Err(error) => {
            eprintln!("SKIP application_oracle_conformance: {error}");
            return;
        }
    };

    // Cross-check: the probe below covers exactly the driveable oracle tags.
    // If the oracle gains/loses a driveable entry, this guard fires so the probe
    // is kept in lock-step (the oracle stays the single source of truth).
    let oracle_tags = driveable_oracle_tags();
    let expected_tags = [
        "get_env2_absent",
        "get_env3_absent",
        "set_env_round_trip",
        "get_env3_present",
        "get_all_env_after_set",
        "get_key_absent",
        "get_all_key_absent",
        "get_all_env_absent",
        "stop_unstarted",
        "get_application_unowned",
    ];
    let mut got_tags: Vec<&str> = oracle_tags.iter().map(String::as_str).collect();
    got_tags.sort_unstable();
    let mut want_tags: Vec<&str> = expected_tags.to_vec();
    want_tags.sort_unstable();
    assert_eq!(
        got_tags, want_tags,
        "the probe's covered tags must match the oracle's driveable tags exactly; \
         update the probe in lock-step with the oracle"
    );

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    // Step 1: boot a scheduler with the real OTP AC (creates ac_tab).
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    let boot_script = BootScript {
        name: "application_oracle_conformance_boot".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("application_controller"),
            module: atom("application_controller"),
            function: atom("start"),
            args: vec![packed_kernel],
        })],
    };

    BootExecutor::new(&mut sched)
        .run(&boot_script)
        .expect("application_oracle_conformance: AC boot failed");

    // Step 2: compile the probe. Each clause reproduces a driveable entry's
    // otp_expr and pattern-matches the oracle's expected_value. The bindings are
    // disjoint per line so a single badmatch localises the failing entry.
    let probe_src = "-module(application_oracle_probe).\n\
                     -export([run/0]).\n\
                     run() ->\n\
                         %% get_env2_absent -> undefined\n\
                         undefined = application:get_env(no_such_app_qqq, no_such_key),\n\
                         %% get_env3_absent -> echoed Default\n\
                         my_default_42 = application:get_env(no_such_app_qqq, no_such_key, my_default_42),\n\
                         %% set_env_round_trip -> {ok, val_present}\n\
                         ok = application:set_env(oracle_probe_app, k_present, val_present),\n\
                         {ok, val_present} = application:get_env(oracle_probe_app, k_present),\n\
                         %% get_env3_present -> stored val (Default ignored)\n\
                         val_present = application:get_env(oracle_probe_app, k_present, ignored_default),\n\
                         %% get_all_env_after_set -> [{k_present, val_present}]\n\
                         [{k_present, val_present}] = application:get_all_env(oracle_probe_app),\n\
                         %% get_key_absent -> undefined\n\
                         undefined = application:get_key(no_such_app_qqq, vsn),\n\
                         %% get_all_key_absent -> undefined\n\
                         undefined = application:get_all_key(no_such_app_qqq),\n\
                         %% get_all_env_absent -> []\n\
                         [] = application:get_all_env(no_such_app_qqq),\n\
                         %% stop_unstarted -> {error, {not_started, App}}\n\
                         {error, {not_started, no_such_app_qqq}} = application:stop(no_such_app_qqq),\n\
                         %% get_application_unowned -> undefined\n\
                         undefined = application:get_application(self()),\n\
                         pass.\n";

    let dir = unique_tmpdir("application-oracle");
    compile_erl(&erlc, &dir, "application_oracle_probe", probe_src);

    // Step 3: load + spawn the probe on the booted scheduler.
    sched.code_path_mut().add_pathz(dir.clone());
    let beam_bytes =
        std::fs::read(dir.join("application_oracle_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower probe .beam");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let run_fn = sched.atom_table().intern("run").expect("intern atom `run`");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_entry(&mut sched, &entry, 500_000);

    match &result {
        EtfTerm::Atom(a) if a.as_str() == "pass" => {
            // Every driveable oracle entry matched OTP behaviour on DREAM.
        }
        other => panic!(
            "application_oracle_probe:run/0 expected atom `pass`; got: {other:?}\n\
             \n\
             A failure means one of the driveable application: oracle entries did not\n\
             hold on DREAM. See crates/dreamvm/tests/oracles/application_oracle.toml\n\
             for the expected values and OTP citations."
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
