//! Live proof for the typed Rust application-config facade.
//!
//! The real OTP application controller owns `ac_tab`. A committed Erlang
//! driver changes one key through `application:set_env/3` and
//! `application:unset_env/2`, calling the macro-generated native BIF after
//! every change. This covers the complete generated-accessor -> `EnvOps` ->
//! interpreter -> live `ac_tab` path.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_native::bif::{Term, bif};
use dreamvm_native::config::{AppEnvError, app_env};
use dreamvm_native::env::EnvOps;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::ReprView;
use erly_symbols::Atom;

#[app_env("kernel")]
mod config {
    #[env("dreamvm_native_pool_size")]
    pub(super) fn pool_size() -> u64;
}

#[bif(
    module = "native_app_env_facade",
    name = "pool_size",
    arity = 0,
    cost = 1,
    wants_env = true
)]
fn configured_pool_size(env: &mut dyn EnvOps) -> Term {
    match config::pool_size(env) {
        Ok(size) => Term::int(size as i64),
        Err(AppEnvError::Undefined { .. }) => Term::atom(Atom::known("undefined")),
        Err(AppEnvError::Decode { .. }) => Term::atom(Atom::known("bad_config")),
        Err(AppEnvError::Lookup { .. }) => Term::atom(Atom::known("config_unavailable")),
    }
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(otp_root.join("lib")) else {
        return Vec::new();
    };
    let mut ebins: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("ebin"))
        .filter(|path| path.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn drive_entry(scheduler: &mut Scheduler, entry: &dreamvm_term::Pid) -> dreamvm_term::Term {
    let mut idle_parks = 0;
    for _ in 0..2_000_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exception) if &pid == entry => {
                panic!("native app-env probe raised an exception: {exception:?}")
            }
            RunResult::Drained => {
                scheduler.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("native app-env probe did not finish within the slot budget")
}

#[test]
fn generated_accessor_reads_changes_from_the_live_application_controller() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: native app-env facade test needs mise OTP 29.0.5");
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP installation has no ebin directories"
    );

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in ebins {
        scheduler.code_path_mut().add_pathz(ebin);
    }

    let atoms = scheduler.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms)
        .expect("kernel.app must be present");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    let boot = BootScript {
        name: "native_app_env_facade_probe".to_owned(),
        version: "1.0".to_owned(),
        instructions: vec![BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("application_controller"),
            module: atom("application_controller"),
            function: atom("start"),
            args: vec![packed_kernel],
        })],
    };
    BootExecutor::new(&mut scheduler)
        .run(&boot)
        .expect("application controller boots");

    let bytes = dreamvm_test_fixtures::fixture_bytes("native_app_env_facade_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse app-env probe fixture");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower app-env probe fixture");
    scheduler.register_module(Arc::new(module.clone()));

    let run = scheduler.atom_table().intern("run").expect("intern run");
    let entry = scheduler.spawn(
        module,
        EntryPoint {
            function: run,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    let result = drive_entry(&mut scheduler, &entry);
    assert!(
        matches!(result.view(), ReprView::Atom(value) if value.atom().as_str() == "pass"),
        "probe expected pass after set/change/unset/decode checks; got {result:?}"
    );
}
