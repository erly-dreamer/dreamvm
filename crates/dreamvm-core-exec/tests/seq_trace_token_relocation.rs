//! A full sequential-trace-token replacement keeps the relocated operand.
//!
//! `erlang:seq_trace(sequential_trace_token, Replacement)` builds the
//! previous-token tuple before parsing the replacement. The tuple builder can
//! collect, relocating the replacement on the caller's heap; the collector
//! rewrites saved-word slots and registers, never caller locals, so the
//! replacement must be read back through its rooted slot before parsing.
//! Each iteration allocates a fresh nursery-filling label, so the
//! previous-token allocation eventually lands on an exhausted nursery and
//! collects mid-BIF; every replacement label must still read back intact.
//!
//! (Pinned OTP accepts only a nil replacement on this branch, so the oracle
//! here is DREAM's own completion of the loop; the branch itself is DREAM's
//! richer writer surface.)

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

const PROBE_SRC: &str = r#"-module(sim_seq_token_reloc).
-export([run/0]).

run() ->
    walk(60000, fill(3000)).

%% Tight token replacements consume a few young words per call, so the
%% previous-token tuple allocation eventually lands on a physically
%% exhausted nursery and collects inside the BIF. The boxed label makes a
%% stale relocated read visible: the read-back label must stay intact.
walk(0, _) ->
    done;
walk(N, Label) ->
    _Prev = erlang:seq_trace(sequential_trace_token,
                             {1, Label, 1, self(), 0}),
    {label, L} = erlang:seq_trace_info(label),
    3000 = erlang:length(L),
    walk(N - 1, Label).

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!("dreamvm_seq_token_reloc_{}", std::process::id()));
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

fn otp(dir: &Path, eval: &str) -> String {
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "exec",
                "--",
                "bash",
                "-c",
                "cd \"$1\" && exec erl +S 2 -noshell -pa . -eval \"$2\"",
                "erl",
            ])
            .arg(dir)
            .arg(eval),
        Duration::from_secs(20),
    );
    assert!(
        output.status.success(),
        "the pinned OTP oracle must run the probe: {output:?}"
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn seq_token_replacement_keeps_the_relocated_operand() {
    let dir = scratch();
    compile(&dir, PROBE_SRC, "sim_seq_token_reloc");
    let bytes = std::fs::read(dir.join("sim_seq_token_reloc.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_seq_token_reloc", "run", &[]);
    sim.run_until_quiescent(4000, 2_000_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let done = RawWord::atom(atoms.intern("done"));
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == done),
        "every token replacement must keep the relocated label: {record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
