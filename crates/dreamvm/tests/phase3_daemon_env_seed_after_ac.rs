//! Daemon env-seed-after-AC probe (Chain A keystone follow-on).
//!
//! Verifies the corrected daemon boot ordering: env tuples collected from
//! `sys.config` / `.app` files are emitted as `BootInstruction::Apply(ets:insert
//! (ac_tab, {{env, App, Key}, Val}))` directives placed **after** the
//! `kernelProcess(application_controller, ...)` instruction.
//!
//! ## What this proves
//!
//! With the old `seed_env_table` approach, DREAM called `ets:new(ac_tab, ...)`
//! before AC started. When the real OTP AC's `init/2` later called
//! `ets:new(ac_tab, ...)` it got `badarg` because the table already existed.
//!
//! This probe drives the corrected sequence directly:
//!
//! 1. `kernelProcess(application_controller, start, [PackedKernel])` -- AC
//!    starts, registers itself, and creates `ac_tab` (OTP
//!    `application_controller.erl:544`).
//! 2. `apply(ets, insert, [ac_tab, {{env, myapp, mykey}, myval}])` -- env-seed
//!    Apply after AC owns the table; `ac_tab` is public so the insert succeeds
//!    (OTP `application_controller.erl:927` -- `set_env_l/2` uses the same shape).
//! 3. Probe asserts that `ac_tab` contains the tuple via a direct ETS lookup.
//!
//! ## Relationship to `collect_daemon_env_tuples` / `run_start_apps`
//!
//! `daemon_cmd::collect_daemon_env_tuples` collects `(app, key, val)` triples
//! from `.app` and `sys.config` sources. `daemon_cmd::run_start_apps` emits them
//! as Apply directives in instruction order, after the kernelProcess directive.
//! This probe inlines that exact instruction sequence so the contract is
//! self-contained and does not depend on the daemon CLI entry point.
//!
//! ## Skipped when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI provisions mise (per
//! `docs/process/bootstrap.md`); locally a developer without mise sees a skip
//! notice and the test exits clean.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Probe: env-seed Apply directives after kernelProcess(application_controller)
/// write into `ac_tab` and are observable via ETS lookup.
#[test]
fn phase3_daemon_env_seed_after_ac() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase3_daemon_env_seed_after_ac: mise OTP 29.0.1 not installed");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // The env tuple to seed: {{env, myapp, mykey}, 42}
    // Shape: {apply, {ets, insert, [ac_tab, {{env, myapp, mykey}, 42}]}}
    let env_object = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("env")),
            EtfTerm::Atom(atom("myapp")),
            EtfTerm::Atom(atom("mykey")),
        ]),
        EtfTerm::SmallInteger(42),
    ]);

    let script = BootScript {
        name: "phase3_daemon_env_seed_after_ac".into(),
        version: "1.0".into(),
        instructions: vec![
            // Step 1: start AC -- it creates ac_tab in init/2.
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            // Step 2: seed env via Apply(ets:insert) AFTER AC has created ac_tab.
            // This is the corrected ordering from collect_daemon_env_tuples /
            // run_start_apps (chain-a-keystone follow-on).
            BootInstruction::Apply(ApplyEntry {
                module: atom("ets"),
                function: atom("insert"),
                args: vec![EtfTerm::Atom(atom("ac_tab")), env_object],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&script);
    if let Err(e) = outcome {
        panic!("phase3_daemon_env_seed_after_ac: boot driver failed:\n  {e}");
    }

    // Assertion: ac_tab contains {{env, myapp, mykey}, 42} after AC started.
    //
    // We look up the seeded value via a direct ETS lookup on the named table.
    // The key in the set table is the first element of the tuple: {env, myapp, mykey}.
    use dreamvm_process::RegName;
    use dreamvm_term::{ReprView, Term};

    let atoms = sched.arc_atom_table();

    // Confirm AC is registered (sanity: AC started successfully).
    let ac_name = atoms.intern("application_controller").expect("atom");
    let ac_pid = match sched.process_table().whereis_name(&ac_name) {
        Some(RegName::Pid(p)) => p,
        other => {
            panic!("application_controller must be registered after kernelProcess; got {other:?}")
        }
    };

    let tab = Term::atom_indexed(atoms.intern("ac_tab").expect("atom"));
    let lookup_key = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("env").expect("atom")),
        Term::atom_indexed(atoms.intern("myapp").expect("atom")),
        Term::atom_indexed(atoms.intern("mykey").expect("atom")),
    ]);

    let (_ctrl, ets_lock) = sched.application_env_mut();
    let ets = ets_lock.read().expect("ets registry lock poisoned");

    let result = ets
        .lookup(&tab, &ac_pid, lookup_key)
        .expect("ac_tab lookup must not fail (table exists, pid is owner)");

    // Extract the value from the result list: [{{{env,myapp,mykey},42}}].
    // The lookup returns a list of matching objects; each object is the full
    // tuple `{{env,myapp,mykey}, 42}`. We extract the second element (42).
    let found_val: Option<Term> = {
        let mut cur = &result;
        let mut val = None;
        while let ReprView::Cons(pair_h, pair_t) = cur.view() {
            if let ReprView::Tuple(elems) = pair_h.view()
                && elems.len() >= 2
            {
                val = Some(elems[1].clone());
                break;
            }
            cur = pair_t;
        }
        val
    };

    assert_eq!(
        found_val,
        Some(Term::int(42)),
        "env tuple seeded via Apply(ets:insert) after AC must be readable from ac_tab; \
         expected {{{{env, myapp, mykey}}, 42}}, got: {found_val:?}"
    );
}
