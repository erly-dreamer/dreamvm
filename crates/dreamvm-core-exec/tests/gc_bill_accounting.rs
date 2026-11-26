//! Between-turn collection charges are carried in full.
//!
//! A remote `erlang:garbage_collect/1` runs on the target between its turns
//! and bills its live-work reductions to the target's next slice. A
//! collection whose bill exceeds the slice budget carries the excess in the
//! process's reductions overdraft, so `process_info(self(), reductions)`
//! grows by the whole charge. Dropping the excess with the taken counter
//! would make a large between-turn collection look cheaper than the work it
//! did; this is DREAM's own reductions accounting, which the public
//! `reductions` item surfaces.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::AtomTable;
use dreamvm_test::toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(sim_gc_bill).
-export([run/0]).

run() ->
    Big = spawn(fun big/0),
    Big ! {build, self()},
    receive
        built -> ok
    end,
    Before = ask_reds(Big),
    ReqId = make_ref(),
    _ = erts_internal:request_system_task(Big, max, {garbage_collect, ReqId, minor}),
    receive
        {garbage_collect, ReqId, true} -> ok
    end,
    After = ask_reds(Big),
    After - Before.

ask_reds(P) ->
    P ! {report, self()},
    receive
        {reds, R} -> R
    end.

big() ->
    receive
        {build, Parent} ->
            Live = fill(200000),
            Parent ! built,
            hold(Live)
    end.

hold(Live) ->
    receive
        {report, Parent} ->
            Parent ! {reds, element(2, erlang:process_info(self(), reductions))},
            hold(Live)
    end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!("dreamvm_gc_bill_{}", std::process::id()));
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
fn between_turn_collection_charge_is_carried_in_full() {
    let dir = scratch();
    compile(&dir, PROBE_SRC, "sim_gc_bill");
    let bytes = std::fs::read(dir.join("sim_gc_bill.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_gc_bill", "run", &[]);
    sim.run_until_quiescent(4000, 400_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let Some(DetachedTerm::Immediate(w)) = &record.normal_return else {
        let name = match &record.uncaught_exception {
            Some((_, DetachedTerm::Immediate(r))) => r.as_atom().and_then(|a| atoms.resolve(a)),
            _ => None,
        };
        let mut t = dreamvm_core_heap::RegionOwner::with_capacity(128, 8);
        let rw = record.exit_reason.materialize_into(&mut t);
        let rendered = t
            .with_turn_read(rw, |read, _| {
                dreamvm_core_heap::term_printer::render_term(read, &atoms, None, rw, i64::MAX, None)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .flatten()
            .unwrap_or_default();
        panic!("the probe must return the charge: {record:?} reason={name:?} exit={rendered}");
    };
    let charge = w.as_small().expect("the charge is a small");
    // The 200k-cell list bills its live words / 16 against a 4000-reduction
    // slice: the whole charge must reach the reductions item, not just the
    // slice-sized head of it.
    assert!(
        charge > 10_000,
        "a between-turn collection above the slice must carry its excess: {charge}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
