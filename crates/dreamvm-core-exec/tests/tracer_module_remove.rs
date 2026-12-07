//! A tracer module that answers `remove` to `trace_status` stops tracing the
//! process entirely: its modifier flags go with its event flags, so
//! `trace_info/2` reports no tracer and no flags afterwards
//! (`is_tracer_ref_enabled`, erl_trace.c).

#![forbid(unsafe_code)]

use std::process::Command;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_bif::{BifRet, BifVal, CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_TRUE, RawWord};
use dreamvm_test_toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(rm_tracer_probe).
-export([run/0]).

run() ->
    P = spawn(fun() ->
                  receive go -> self() ! x end,
                  receive x -> ok end,
                  receive stop -> ok end
              end),
    1 = erlang:trace(P, true, [send, timestamp, {tracer, rm_tracer, []}]),
    P ! go,
    receive after 50 -> ok end,
    {{tracer, []}, {flags, []}} = {erlang:trace_info(P, tracer), erlang:trace_info(P, flags)},
    exit(P, kill),
    true.
"#;

/// The tracer module's BEAM side; its functions are the NIFs the test registers.
const TRACER_SRC: &str = r#"-module(rm_tracer).
-export([enabled/3, trace/5]).
enabled(_, _, _) -> erlang:nif_error(undef).
trace(_, _, _, _, _) -> erlang:nif_error(undef).
"#;

fn enabled_remove<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_atom_str("remove")
}

fn trace_ok<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    env.ret_atom_str("ok")
}

fn register_nif(
    function: &'static str,
    arity: u32,
    func: for<'a, 'call, 'b> fn(&mut CoreBifEnv<'a, 'call, 'b>, &[BifVal<'call>]) -> BifRet<'call>,
) {
    let reg = CoreBifRegistration {
        module: "rm_tracer",
        function,
        arity,
        base_cost: 1,
        capability: None,
        is_public: false,
        wants_process: false,
        func,
        reentrant: None,
        native_impl: "dreamvm-core-exec::tracer_module_remove_test",
        origin: "test",
    };
    CoreBifRegistry::upsert_dev_bif(&reg, "rm_tracer", 1).expect("register a tracer NIF");
}

#[test]
fn a_removed_tracer_module_leaves_no_flags_behind() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    register_nif("enabled", 3, enabled_remove);
    register_nif("trace", 5, trace_ok);

    let dir = std::env::temp_dir().join(format!("dreamvm_rm_tracer_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut sim = SimCluster::new(1, 42);
    sim.code_server.set_dev_reload_enabled(true);
    for (name, src) in [("rm_tracer", TRACER_SRC), ("rm_tracer_probe", PROBE_SRC)] {
        let erl = dir.join(format!("{name}.erl"));
        std::fs::write(&erl, src).unwrap();
        let output = output_bounded(
            Command::new("mise")
                .current_dir(CRATE_DIR)
                .args(["exec", "--", "erlc", "+deterministic", "-o"])
                .arg(&dir)
                .arg(&erl)
                .env("ERL_CRASH_DUMP", "/dev/null"),
            Duration::from_secs(5),
        );
        assert!(output.status.success(), "{output:?}");
        let bytes = std::fs::read(dir.join(format!("{name}.beam"))).unwrap();
        let module = load_beam_module(&bytes, &sim.atoms).unwrap();
        sim.load_beam_module(module, 100, 100).unwrap();
    }
    let pid = sim.spawn_beam_mfa("rm_tracer_probe", "run", &[]);
    sim.run_until_quiescent(1_000, 1_000);
    let record = sim.completed_record(pid).expect("the probe finishes");
    if let Some((_, DetachedTerm::Immediate(reason))) = &record.uncaught_exception {
        panic!(
            "raised {:?}",
            reason.as_atom().and_then(|a| sim.atoms.resolve(a))
        );
    }
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "{record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
