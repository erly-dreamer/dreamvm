//! An explicit thaw releases through the same ordered channel as the freeze
//! admission.
//!
//! `dreamvm_debug:freeze/2,3` posts its target suspension monitors through
//! the buffered turn-event list, published at the caller's turn end. An
//! explicit `dreamvm_debug:thaw/1` inside that same turn must ride the same
//! list, after the monitors: the target then admits the suspension and
//! releases it, in order. Sending the demonitor immediately instead lets it
//! overtake the buffered monitors — the target folds a demonitor with no
//! matching suspension away, then admits a suspension whose lease is already
//! gone, leaving it suspended with no owner.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test::toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(sim_freeze_thaw_order).
-export([run/0]).

run() ->
    Victim = spawn(fun victim/0),
    erlang:yield(),
    {ok, Lease, _Frozen} = dreamvm_debug:freeze(Victim, process),
    ok = dreamvm_debug:thaw(Lease),
    Victim ! {work, self()},
    receive
        {done, Victim} -> done_ok
    after 1000 ->
        stuck
    end.

victim() ->
    receive
        {work, Parent} -> Parent ! {done, self()}
    end.
"#;

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!("dreamvm_freeze_thaw_{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn compile(dir: &Path, src: &str, module: &str) {
    let erl_path = dir.join(format!("{module}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args(["exec", "--", "erlc", "+deterministic"])
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(3),
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn same_turn_thaw_releases_the_frozen_target() {
    let dir = scratch();
    compile(&dir, PROBE_SRC, "sim_freeze_thaw_order");
    let bytes = std::fs::read(dir.join("sim_freeze_thaw_order.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_freeze_thaw_order", "run", &[]);
    sim.set_target_actor(Some(pid));
    sim.run_until_quiescent(4000, 400_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let done_ok = RawWord::atom(atoms.intern("done_ok"));
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == done_ok),
        "a thaw in the freeze's turn must release the target: {record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
