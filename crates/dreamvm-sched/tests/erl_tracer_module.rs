//! End-to-end proof of custom `erl_tracer` MODULE support: a tracee whose
//! tracer is a `{tracer, Module, State}` gets `Module:enabled/3` +
//! `Module:trace/5` invoked per trace event, via the native-callback-into-BEAM
//! transient applier (`docs/design/native/native-callback-into-beam.md`).
//!
//! ## Callback contract (verified vs OTP 29 source, NOT assumed)
//!
//! `erts/preloaded/src/erl_tracer.erl`:
//!   - `enabled(TraceTag, TracerState, Tracee) -> trace | discard | remove`
//!   - `trace(TraceTag, TracerState, Tracee, TraceTerm, Opts) -> ok`
//!
//! `erts/emulator/beam/erl_trace.c::send_to_tracer_nif_raw` (3181) +
//! `call_enabled_tracer` (3281): `enabled` gates the event; on `trace` the
//! `trace/5` callback is called with `argv = {Tag, State, Tracee, Msg, Opts}`
//! where `Msg` is the 4th element of the OTP process-tracer tuple and the
//! optional 5th element rides in `Opts` -- `#{extra => _}` for send / spawn /
//! exit-family tags (`am_extra` at 3207), `#{match_spec_result => _}` for a
//! `call` PAM result. A `discard` verdict suppresses `trace/5`.
//!
//! ## Differential stance
//!
//! OTP *requires* a tracer module's callbacks to be NIFs (`erts_term_to_tracer`
//! -> `lookup_tracer_nif`, `erl_trace.c`); a pure-bytecode tracer is REJECTED
//! with `badarg` on real OTP. DREAM instead runs the callbacks as loaded
//! bytecode through the apply trampoline -- the additive extension the task
//! brief directs, aligned with `erl_tracer.erl`'s own note that the NIF-only
//! limitation "can be removed in a future release". So a live-OTP oracle cannot
//! run the SAME bytecode tracer; the assertions below pin the `(Tag, Tracee,
//! TraceTerm, Opts)` shapes to the OTP source contract cited above. DREAM's
//! underlying process-tracer tuples are already differentially verified against
//! OTP elsewhere, and this decomposition follows `erl_trace.c:3181-3247`
//! verbatim, so the module-tracer terms are OTP-faithful by construction.
//!
//! Everything here is real: the tracer + workload is a `.beam` fixture compiled
//! by the `mise`-pinned OTP 29 `erlc`, run on a real `Scheduler` through the
//! real scheduler-side trace-emit + module-trace drain + transient-applier path.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-erl-tracer-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

// A custom erl_tracer MODULE + a deterministic workload, in one fixture.
//
// `enabled/3` forwards an `{enabled, Tag}` marker to the collector (the State's
// pid) for EVERY probe, then returns its verdict: `discard` for `'receive'`,
// `trace` for everything else. `trace/5` forwards a `{traced, ...}` marker.
// Because `enabled` fires for every event but `trace` only fires on a `trace`
// verdict, the collected markers prove BOTH that the callbacks are invoked AND
// that the `discard` verdict is honoured (no `receive` ever reaches `trace/5`).
//
// `worker/1` performs a fixed, countable sequence under `[send,'receive',procs]`
// tracing: receive(go), send(ping) + receive(ping), spawn(child), exit(normal).
const PROBE_SRC: &str = "\
-module(erl_tracer_probe).
-export([enabled/3, trace/5, scenario/1, worker/1, nothing/0]).

enabled(TraceTag, {Collector, _Mode}, _Tracee) ->
    Collector ! {enabled, TraceTag},
    verdict(TraceTag).

verdict('receive') -> discard;
verdict(_) -> trace.

trace(TraceTag, {Collector, _Mode}, Tracee, TraceTerm, Opts) ->
    Collector ! {traced, TraceTag, Tracee, TraceTerm, Opts},
    ok.

nothing() -> ok.

worker(_) ->
    receive go -> ok end,
    self() ! ping,
    receive ping -> ok end,
    _ = spawn(erl_tracer_probe, nothing, []),
    exit(normal).

scenario(_) ->
    Self = self(),
    State = {Self, on},
    Worker = spawn(erl_tracer_probe, worker, [ignore]),
    erlang:trace(Worker, true, ['send', 'receive', 'procs', {tracer, erl_tracer_probe, State}]),
    Worker ! go,
    %% Deterministic total: enabled fires 5x (receive x2, send, spawn, exit);
    %% trace fires 3x (send, spawn, exit -- receive is discarded). 8 markers.
    collect(8, []).

collect(0, Acc) -> lists:reverse(Acc);
collect(N, Acc) ->
    receive
        M -> collect(N - 1, [M | Acc])
    end.
";

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

fn scheduler_with_probe(dir: &Path, erlc: &Path) -> Scheduler {
    let erl = dir.join("erl_tracer_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for erl_tracer_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("erl_tracer_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact tracer fixture owner");
    sched
}

/// Apply `erl_tracer_probe:scenario/0` on the VM and pump the scheduler until
/// the collected marker list comes back down the native one-shot.
fn run_scenario(sched: &mut Scheduler) -> Vec<EtfTerm> {
    let handle = sched.native_callback_handle();
    let mut rx = handle
        .request(
            atom("erl_tracer_probe"),
            atom("scenario"),
            vec![EtfTerm::Atom(atom("ignore"))],
        )
        .expect("scenario request queued");

    for _ in 0..200_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(result) => return into_list(&result),
            Err(dreamvm_sched::NativeCallbackTryRecvError::Empty) => continue,
            Err(dreamvm_sched::NativeCallbackTryRecvError::Closed) => {
                panic!("scenario result channel closed with no value")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Err(dreamvm_sched::NativeCallbackTryRecvError::Projection(error)) => {
                panic!("scenario result projection failed: {error}")
            }
        }
    }
    panic!("custom-tracer scenario did not resolve within the slot budget");
}

fn into_list(t: &EtfTerm) -> Vec<EtfTerm> {
    match t {
        EtfTerm::Nil => Vec::new(),
        EtfTerm::List { elements, tail } => {
            assert!(matches!(**tail, EtfTerm::Nil), "expected a proper list");
            elements.clone()
        }
        other => panic!("expected the collected marker list, got {other:?}"),
    }
}

fn as_atom(t: &EtfTerm) -> &str {
    match t {
        EtfTerm::Atom(a) => a.as_str(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

/// Count of `{enabled, Tag}` markers with the given tag.
fn count_enabled(markers: &[EtfTerm], tag: &str) -> usize {
    markers
        .iter()
        .filter(|m| match m {
            EtfTerm::Tuple(e) if e.len() == 2 => {
                as_atom(&e[0]) == "enabled" && as_atom(&e[1]) == tag
            }
            _ => false,
        })
        .count()
}

/// Find the `{traced, Tag, Tracee, Term, Opts}` marker for `tag`, if any.
fn find_traced<'a>(markers: &'a [EtfTerm], tag: &str) -> Option<&'a [EtfTerm]> {
    markers.iter().find_map(|m| match m {
        EtfTerm::Tuple(e)
            if e.len() == 5 && as_atom(&e[0]) == "traced" && as_atom(&e[1]) == tag =>
        {
            Some(e.as_slice())
        }
        _ => None,
    })
}

/// The `extra` value from an `Opts` map, if present.
fn opts_extra(opts: &EtfTerm) -> Option<&EtfTerm> {
    match opts {
        EtfTerm::Map(pairs) => pairs.iter().find_map(|(k, v)| match k {
            EtfTerm::Atom(a) if a.as_str() == "extra" => Some(v),
            _ => None,
        }),
        _ => None,
    }
}

#[test]
fn custom_tracer_module_receives_common_events_and_honours_enabled() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("common");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let markers = run_scenario(&mut sched);
    assert_eq!(
        markers.len(),
        8,
        "expected 5 enabled + 3 traced markers, got: {markers:#?}"
    );

    // enabled/3 fired for EVERY event, including the two `receive`s (go, ping).
    assert_eq!(
        count_enabled(&markers, "receive"),
        2,
        "enabled/3 must be called for each receive event"
    );
    assert_eq!(count_enabled(&markers, "send"), 1);
    assert_eq!(count_enabled(&markers, "spawn"), 1);
    assert_eq!(count_enabled(&markers, "exit"), 1);

    // discard verdict honoured: NO receive event reached trace/5.
    assert!(
        find_traced(&markers, "receive").is_none(),
        "a `discard` verdict must suppress the trace/5 callback"
    );

    // send: TraceTerm == the message `ping`; Opts carries the recipient as
    // `extra` (OTP `send_to_tracer_nif_raw` extra arg).
    let send = find_traced(&markers, "send").expect("send event must reach trace/5");
    assert!(
        matches!(&send[2], EtfTerm::Pid(_)),
        "Tracee is the worker pid"
    );
    assert_eq!(as_atom(&send[3]), "ping", "send TraceTerm is the message");
    assert!(
        matches!(opts_extra(&send[4]), Some(EtfTerm::Pid(_))),
        "send Opts must carry the recipient pid under `extra`, got {:?}",
        &send[4]
    );

    // spawn: TraceTerm == the child pid; Opts `extra` == the spawn MFA tuple.
    let spawn = find_traced(&markers, "spawn").expect("spawn event must reach trace/5");
    assert!(
        matches!(&spawn[3], EtfTerm::Pid(_)),
        "spawn TraceTerm is the child pid, got {:?}",
        &spawn[3]
    );
    assert!(
        matches!(opts_extra(&spawn[4]), Some(EtfTerm::Tuple(_))),
        "spawn Opts must carry the MFA under `extra`, got {:?}",
        &spawn[4]
    );

    // exit: TraceTerm == the reason `normal`; no `extra`.
    let exit = find_traced(&markers, "exit").expect("exit event must reach trace/5");
    assert_eq!(as_atom(&exit[3]), "normal", "exit TraceTerm is the reason");
    assert!(
        opts_extra(&exit[4]).is_none(),
        "exit carries no `extra` in Opts"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
