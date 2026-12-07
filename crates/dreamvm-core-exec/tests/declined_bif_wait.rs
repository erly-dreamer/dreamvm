//! A call its BIF declined waits for the module with its Erlang definition to load, and
//! for that module's `on_load` function, without calling the BIF again.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use core::cell::Cell;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, decline_call, yield_core_bif};
use dreamvm_core_bif::{BifCtx, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord};

thread_local! {
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

fn decline<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    CALLS.set(CALLS.get() + 1);
    decline_call()
}

struct DeclineLater;

impl CoreYieldingBif for DeclineLater {
    fn step(
        &mut self,
        _: &mut BifCtx<'_>,
        _: &AtomTable,
        _: &mut ColdResourceTable,
        _: &mut ProcWordVec,
        _: u32,
    ) -> CoreYieldStep {
        CoreYieldStep::Decline { reductions: 1 }
    }
}

fn decline_later<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    CALLS.set(CALLS.get() + 1);
    let roots = ProcWordVec::new_in(OriginAlloc::new());
    yield_core_bif(Box::new(DeclineLater), roots)
}

// The loader keeps the Erlang definition of these two. This test does not link the
// crate with their real BIFs.
macro_rules! probes {
    ($(($name:literal, $arity:literal, $func:path)),*) => {
        $(dreamvm_core_code::inventory::submit! {
            CoreBifRegistration {
                module: "lists",
                function: $name,
                arity: $arity,
                base_cost: 1,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $func,
                native_impl: "test",
                origin: module_path!(),
                reentrant: None,
            }
        })*
    };
}

probes![("seq", 2, decline), ("seq", 3, decline_later)];

const CALLER: &str = "-module(declined_caller).
-export([now/1, later/1, tail/1, applied/1, missing/1]).

now(X) -> is({defined, X, [X]}, lists:seq(X, [X])).
later(X) -> is({defined, X, [X], 1}, lists:seq(X, [X], 1)).
tail(X) -> is({defined, X, [X]}, seq(X)).
seq(X) -> lists:seq(X, [X]).
applied(X) -> is({defined, X, [X]}, apply(fun lists:seq/2, [X, [X]])).
missing(X) ->
    is({error, undef, {lists, seq, [X, [X]], []}},
       try lists:seq(X, [X]) catch C:R:S -> {C, R, hd(S)} end).

is(Expected, Expected) -> ok;
is(_, _) -> unexpected.
";

const LISTS: &str = "-module(lists).
-export([seq/2, seq/3]).
-ifdef(ON_LOAD).
-on_load(init/0).
init() -> receive after 20 -> ok end.
-endif.
seq(A, B) -> {defined, A, B}.
seq(A, B, C) -> {defined, A, B, C}.
";

fn compile(module: &str, src: &str) -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover pinned OTP");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let dir = std::env::temp_dir().join(format!("declined_{module}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create directory");
    let file = dir.join(format!("{module}.erl"));
    std::fs::write(&file, src).expect("write source");
    let output = dreamvm_test_toolchain::output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(&dir)
            .arg(&file),
        Duration::from_secs(15),
    );
    assert!(output.status.success(), "{output:?}");
    let beam = std::fs::read(dir.join(format!("{module}.beam"))).expect("read beam");
    let _ = std::fs::remove_dir_all(&dir);
    beam
}

/// Asserts that `declined_caller:function(7)` returns `ok` after one BIF call.
fn check(caller: &[u8], function: &str, lists: Option<Vec<u8>>) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(caller, &atoms).expect("load caller"));
    cs.set_autoloader(Arc::new(move |name: &str, _: &[String]| {
        let beam = lists.clone().filter(|_| name == "lists")?;
        Some((beam, "lists.beam".to_owned()))
    }));
    let mut sim = SimCluster::with_code_and_atoms(1, 7, Arc::new(cs), Arc::clone(&atoms));
    CALLS.set(0);
    let seven = DetachedTerm::Immediate(RawWord::small(7));
    let pid = sim.spawn_beam_mfa("declined_caller", function, &[seven]);
    sim.run_until_quiescent(2_000, 20_000);
    let record = sim.completed_record(pid).expect("completed");
    let Some(DetachedTerm::Immediate(returned)) = &record.normal_return else {
        panic!("{function}: {:?}", record.normal_return);
    };
    let ok = RawWord::atom(dreamvm_core_word::ATOM_OK);
    assert_eq!((*returned, CALLS.take()), (ok, 1), "{function}");
}

#[test]
fn a_declined_call_waits_for_its_definition_after_one_bif_call() {
    let caller = compile("declined_caller", CALLER);
    for on_load in ["", "-define(ON_LOAD, true).\n"] {
        let lists = compile("lists", &format!("{on_load}{LISTS}"));
        for function in ["now", "later", "tail", "applied"] {
            check(&caller, function, Some(lists.clone()));
        }
    }
    check(&caller, "missing", None);
}
